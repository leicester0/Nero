//! Explicit reviewed text-only import. No source paths, executable attachments,
//! metadata-triggered dependencies, templating or runtime verification.
use crate::support_path::{safe_component,safe_text,MAX_TEXT};
use nero_core::types::Skill;
use serde_yaml::Value;

pub(crate) fn identifier(value:&str)->bool{
    !value.is_empty() && value.len()<=64 && safe_component(value) &&
        value.as_bytes().first().is_some_and(|b|b.is_ascii_lowercase()||b.is_ascii_digit()) &&
        value.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||matches!(b,b'.'|b'_'|b'-'))
}
fn plain_scalar(v:&Value,max_chars:usize)->Option<&str>{
    let text=v.as_str()?;
    if text.trim().is_empty() || text.chars().count()>max_chars || text.chars().any(char::is_control){return None;}
    Some(text)
}
pub(crate) fn candidate(name:&str,raw:&str)->Option<Skill>{
    candidate_with_references(name,raw,&[])
}
pub(crate) fn bundle_candidate(name:&str,raw:&str,refs:&[(String,String)])->Option<Skill>{
    if !(1..=8).contains(&refs.len()){return None;}
    let mut total=0usize;
    let mut names=std::collections::HashSet::new();
    for (path,text) in refs{
        let basename=path.strip_prefix("references/")?;
        if !safe_component(basename) || basename.contains('/') ||
            !basename.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||matches!(b,b'.'|b'_'|b'-')) ||
            !(basename.ends_with(".md")||basename.ends_with(".txt")) ||
            !names.insert(path.as_str()){return None;}
        if text.trim().is_empty() || text.contains('\r') || !safe_text(text) ||
            !nero_config::curated_memory::safe_prompt_entry(text){return None;}
        if forbidden_markup(&text.to_ascii_lowercase(),false){return None;}
        total=total.checked_add(text.len())?;
        if total>MAX_TEXT{return None;}
    }
    candidate_with_references(name,raw,refs)
}
fn forbidden_markup(lower:&str,allow_refs:bool)->bool{
    ["```","~~~","!`","{{","{%","<script","<iframe","templates/","scripts/","assets/","!["]
        .iter().any(|p|lower.contains(p)) || (!allow_refs && lower.contains("references/"))
}
/// Only exact direct reference literals in inline code or a Markdown link
/// target. No loose paths, traversal, query/fragment, case alias or missing
/// attachment. Every supplied attachment must be explicitly cited.
fn referenced_files(body:&str,refs:&[(String,String)])->bool{
    // Conservative single-line, single-backtick spans only. Do not attempt to
    // interpret escapes, multi-backtick spans, or malformed cross-line markup.
    // Raw HTML and indented code can hide text that superficially resembles
    // Markdown citations. This portable subset intentionally rejects them.
    if body.contains('<'){return false;}
    let lower=body.to_ascii_lowercase();
    let mut seen=std::collections::HashSet::new();
    for (line,lower_line) in body.split('\n').zip(lower.split('\n')){
        // Byte positions are valid UTF-8 boundaries because delimiters and
        // search terms are ASCII and ASCII folding preserves length.
        // Four spaces or any tab in a leading ASCII whitespace prefix can
        // introduce indented code (including mixed space/tab prefixes).
        if lower_line.contains("references/"){
            let mut indent=line.bytes().take_while(|b|matches!(b,b' '|b'\t'));
            if line.starts_with("    ") || indent.any(|b|b==b'\t'){return false;}
        }
        let mut spans=Vec::new();
        let mut open=None;
        for (position,_) in line.match_indices('`'){
            if line.as_bytes().get(position.wrapping_sub(1))==Some(&b'\\') ||
                line.as_bytes().get(position+1)==Some(&b'`') {return false;}
            if let Some(start)=open.take(){spans.push((start,position));}
            else{open=Some(position);}
        }
        if open.is_some(){return false;}
        // Reject nested/unbalanced/escaped brackets on citation lines.
        // Track simple label pairs outside single-code spans in one pass.
        let mut labels=Vec::new();
        let mut label_open=None;
        let mut span_index=0;
        if lower_line.contains("references/"){
            for (position,b) in line.bytes().enumerate(){
                while spans.get(span_index).is_some_and(|(_,end)|*end<position){span_index+=1;}
                if spans.get(span_index).is_some_and(|(begin,end)|*begin<=position&&position<=*end){continue;}
                if matches!(b,b'['|b']'){
                    if line.as_bytes().get(position.wrapping_sub(1))==Some(&b'\\'){return false;}
                    if b==b'['{
                        if label_open.replace(position).is_some(){return false;}
                    }else{
                        let Some(begin)=label_open.take() else{return false;};
                        labels.push((begin,position));
                    }
                }
            }
            if label_open.is_some(){return false;}
        }
        for (start,_) in lower_line.match_indices("references/"){
            let Some(before)=line[..start].chars().next_back() else{return false;};
            let end=match before{'`'=>'`','('=>')',_=>return false};
            let Some(offset)=line[start..].find(end) else{return false;};
            let finish=start+offset;
            let path=&line[start..finish];
            if !refs.iter().any(|(p,_)|p==path){return false;}
            if before=='`'{
                if spans.binary_search(&(start-1,finish)).is_err(){return false;}
            }else{
                // A parenthesized path is not itself a Markdown link. Require
                // the actual unescaped [label](target) shape, outside code.
                let Some(prefix)=line[..start-1].strip_suffix(']') else{return false;};
                let Ok(label_index)=labels.binary_search_by_key(&prefix.len(),|(_,end)|*end) else{return false;};
                let label_start=labels[label_index].0;
                let label=&prefix[label_start+1..];
                if label.trim().is_empty() || label.contains(['[',']','\\','`']) ||
                    prefix.as_bytes().get(label_start.wrapping_sub(1)).is_some_and(|b|matches!(b,b'\\'|b'!')) ||
                    spans.get(spans.partition_point(|(_,end)|*end<label_start)).is_some_and(|(begin,_)|*begin<=finish){return false;}
            }
            seen.insert(path);
        }
    }
    seen.len()==refs.len()
}
fn candidate_with_references(name:&str,raw:&str,refs:&[(String,String)])->Option<Skill>{
    if raw.len()>MAX_TEXT || raw.contains('\r') || !safe_text(raw) ||
        !nero_config::curated_memory::safe_prompt_entry(raw){return None;}
    let (header,body)=raw.strip_prefix("---\n")?.split_once("\n---\n")?;
    if header.len()>16*1024 || body.trim().is_empty(){return None;}
    let parsed:Value=serde_yaml::from_str(header).ok()?;
    let mapping=parsed.as_mapping()?;
    if mapping.len()>8{return None;}
    for (k,v) in mapping{
        match k.as_str()?{
            "name"|"category"=>{if !identifier(plain_scalar(v,64)?){return None;}},
            "description"=>{plain_scalar(v,1024)?;},
            "version"|"author"|"license"=>{plain_scalar(v,128)?;},
            "tags"=>{
                let list=v.as_sequence()?;
                if list.len()>16 || list.iter().any(|v|plain_scalar(v,80).is_none()){return None;}
            }
            // No dependency/credential/platform declarations, arbitrary
            // metadata, plugins, hooks, or implicit supporting files.
            _=>return None,
        }
    }
    let declared=plain_scalar(mapping.get(Value::String("name".into()))?,64)?;
    if declared!=name || !identifier(name){return None;}
    let description=plain_scalar(mapping.get(Value::String("description".into()))?,1024)?.to_owned();
    let category=mapping.get(Value::String("category".into())).and_then(Value::as_str).map(str::to_owned);
    // Deliberately strict plain text subset. Not a complete detector; the
    // owner still reviews the exact supplied document and no execution is
    // performed here. Plain Markdown links needing assets/tools are excluded.
    let lower=raw.to_ascii_lowercase();
    if forbidden_markup(&lower,!refs.is_empty()){return None;}
    if !refs.is_empty() && (header.to_ascii_lowercase().contains("references/")||!referenced_files(body,refs)){return None;}
    Some(Skill{name:name.to_owned(),category,description:Some(description),content:body.trim_start_matches('\n').to_owned()})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn text_bundle_original_support_path_subset(){
        let fixture:serde_json::Value=serde_json::from_str(include_str!("../tests/fixtures/supporting_text_upstream.json")).unwrap();
        let rows=fixture["cases"].as_array().unwrap();assert!(rows.len()>=90);
        for row in rows{
            let path=row["path"].as_str().unwrap();
            // Prior oracle records original validator decisions plus native
            // supporting allowlist. Bundle intentionally accepts only the
            // narrower direct lower-case reference text subset.
            let expected=row["native_expected"].as_bool().unwrap() &&
                path.starts_with("references/") && path.split('/').count()==2 &&
                path==path.to_ascii_lowercase();
            let raw=format!("---\nname: sample\ndescription: Local guide.\n---\n# Guide\nSee `{path}`.");
            let got=bundle_candidate("sample",&raw,&[(path.into(),"# Synthetic reference".into())]).is_some();
            assert_eq!(got,expected,"{row}");
            if got{assert_eq!(row["upstream_accept"],true);}
        }
    }
    #[test]
    fn text_bundle_rejects_ambiguous_attachment_markup(){
        let refs=[("references/one.md".into(),"# Synthetic reference".into())];
        let doc=|body:&str|format!("---\nname: sample\ndescription: Local guide.\n---\n# Guide\n{body}");
        for body in [
            "See (references/one.md).",
            "See [label] (references/one.md).",
            r"See \[label](references/one.md).",
            r"See \`references/one.md`.",
            "See ``references/one.md``.",
            "See `unclosed\nreferences/one.md`.",
            "See `label`references/one.md`.",
            "See `[label](references/one.md)`.",
            "See [](references/one.md).",
            "See [[label](references/one.md).",
            "See [outer [label](references/one.md)].",
            "See [label with ] bracket](references/one.md).",
            "See ![label](references/one.md).",
            "    `references/one.md`",
            " \t`references/one.md`",
            "  \t`references/one.md`",
            "\t `references/one.md`",
            "<!-- `references/one.md` -->",
        ]{
            assert!(bundle_candidate("sample",&doc(body),&refs).is_none(),"{body}");
        }
        for body in [
            "See [readme](references/one.md).",
            "   [readme](references/one.md).",
            "See\t[readme](references/one.md).",
            "See `references/one.md`.",
            "See [Tēnā koe](references/one.md) and `references/one.md`.",
            "See `ordinary code`, then `references/one.md`.",
        ]{
            assert!(bundle_candidate("sample",&doc(body),&refs).is_some(),"{body}");
        }
    }
    #[test]
    fn text_import_source_derived_strict_subset(){
        let fixture:serde_json::Value=serde_json::from_str(include_str!("../tests/fixtures/text_import_upstream.json")).unwrap();
        let rows=fixture["cases"].as_array().unwrap();
        assert!(rows.len()>=30);
        for row in rows{
            let got=candidate(row["name"].as_str().unwrap(),row["raw"].as_str().unwrap()).is_some();
            assert_eq!(Some(got),row["native_expected"].as_bool(),"{row}");
            if got{assert_eq!(row["upstream_accept"],true);}
        }
    }
    #[test]
    fn text_import_native_subset(){
        let raw="---\nname: sample\ndescription: Ka pai.\nversion: '1.0'\nlicense: MIT\ntags: [local]\n---\n# Aroha\n- Tēnā koe.\n";
        let skill=candidate("sample",raw).unwrap();
        assert_eq!(skill.description.as_deref(),Some("Ka pai."));
        assert!(skill.content.contains("Tēnā koe"));
        assert!(candidate("other",raw).is_none());
        for header in ["deps: [curl]","metadata: {unknown: true}","required_credential_files: [private]","platforms: [linux]","category: ../other","tags: [true]","name: duplicate"]{
            let raw=format!("---\nname: sample\ndescription: Safe.\n{header}\n---\n# Text");
            assert!(candidate("sample",&raw).is_none(),"{header}");
        }
        for body in ["# Text\n```sh\necho run\n```","# Text\n!`echo run`","# Text\nSee scripts/run.sh","# Text\n{{ value }}","# Text\npassword: synthetic"]{
            let raw=format!("---\nname: sample\ndescription: Safe.\n---\n{body}");
            assert!(candidate("sample",&raw).is_none(),"{body}");
        }
        assert!(candidate("sample","---\r\nname: sample\r\ndescription: Safe.\r\n---\r\n# Text").is_none());
    }
}
