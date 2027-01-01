//! Deliberately small local document presentation grammar. No inline HTML,
//! hyperlink, image, include, executable code, or network/file expansion.
//! The input must already be approved through the project text reader.
#[derive(Clone,Debug,PartialEq,Eq)]
pub enum Block {
    Heading(u8,String),
    Paragraph(String),
    List{ordered:bool,items:Vec<String>},
    Code(String),
}
pub fn markdown_name(name:&str)->bool{
    name.rsplit_once('.').is_some_and(|(_,ext)|ext.eq_ignore_ascii_case("md")||ext.eq_ignore_ascii_case("markdown"))
}
fn heading(line:&str)->Option<(u8,&str)>{
    let n=line.bytes().take_while(|b|*b==b'#').count();
    if (1..=6).contains(&n){line[n..].strip_prefix(' ').map(|text|(n as u8,text))}else{None}
}
fn item(line:&str)->Option<(bool,&str)>{
    if let Some(s)=line.strip_prefix("- ").or_else(||line.strip_prefix("* ")).or_else(||line.strip_prefix("+ ")){return Some((false,s));}
    let n=line.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&n){line[n..].strip_prefix(". ").map(|s|(true,s))}else{None}
}
fn fence(line:&str)->Option<(u8,usize)>{
    let b=*line.as_bytes().first()?;
    if !matches!(b,b'`'|b'~'){return None;}
    let n=line.bytes().take_while(|v|*v==b).count();
    (n>=3).then_some((b,n))
}
/// Only top-level ATX headings, flat lists, paragraphs and fenced literal
/// code. Inline Markdown and anything unsupported stays literal. No parser
/// output can carry raw markup or active links.
pub fn blocks(text:&str)->Vec<Block>{
    if text.len()>nero_config::project_registry::MAX_PROJECT_TEXT_BYTES as usize{return Vec::new();}
    let mut lines=text.lines().peekable();
    let mut result=Vec::new();
    while let Some(line)=lines.next(){
        if line.trim().is_empty(){continue;}
        if let Some((ch,n))=fence(line){
            let mut code=String::new();
            for value in lines.by_ref(){
                if fence(value).is_some_and(|(c,len)|c==ch&&len>=n&&value[len..].trim().is_empty()){break;}
                code.push_str(value);code.push('\n');
            }
            result.push(Block::Code(code));continue;
        }
        if let Some((level,title))=heading(line){result.push(Block::Heading(level,title.into()));continue;}
        if let Some((ordered,text))=item(line){
            let mut items=vec![text.into()];
            while let Some((kind,value))=lines.peek().and_then(|s|item(s)){
                if kind!=ordered{break;}
                items.push(value.into());lines.next();
            }
            result.push(Block::List{ordered,items});continue;
        }
        let mut paragraph=line.to_string();
        while let Some(next)=lines.peek(){
            if next.trim().is_empty()||heading(next).is_some()||item(next).is_some()||fence(next).is_some(){break;}
            paragraph.push('\n');paragraph.push_str(next);lines.next();
        }
        result.push(Block::Paragraph(paragraph));
    }
    result
}
pub(crate) fn html(text:&str)->String{
    use crate::native_workspace::escape;
    use std::fmt::Write;
    let mut out=String::new();
    for block in blocks(text){
        match block{
            Block::Heading(level,s)=>{let _=write!(out,"<h{level}>{}</h{level}>",escape(&s));}
            Block::Paragraph(s)=>{let _=write!(out,"<p>{}</p>",escape(&s));}
            Block::Code(s)=>{let _=write!(out,"<div class=\"markdown-code\"><code>{}</code></div>",escape(&s));}
            Block::List{ordered,items}=>{
                let tag=if ordered{"ol"}else{"ul"};let _=write!(out,"<{tag}>");
                for item in items{let _=write!(out,"<li>{}</li>",escape(&item));}
                let _=write!(out,"</{tag}>");
            }
        }
    }
    out
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn bounded_markdown_subset_never_creates_active_markup(){
        let text="# Review\n\nParagraph <script>alert(1)</script> [link](https://invalid.example) ![image](file:///private)\n\n- First\n- Second\n\n1. One\n2. Two\n\n```html\n<img src=x>\n```";
        let rendered=html(text);
        assert!(rendered.contains("<h1>Review</h1>")&&rendered.contains("<ul><li>First</li><li>Second</li></ul>")&&rendered.contains("<ol><li>One</li><li>Two</li></ol>"));
        assert!(rendered.contains("&lt;script&gt;")&&rendered.contains("[link](https://invalid.example)")&&rendered.contains("![image](file:///private)")&&rendered.contains("&lt;img src=x&gt;"));
        assert!(!rendered.contains("<script")&&!rendered.contains("<img ")&&!rendered.contains("<a "));
    }
}
