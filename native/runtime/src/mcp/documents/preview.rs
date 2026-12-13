//! Read immutable Git blobs and guarded worktree snapshots with the same bounded
//! parsers as the document tools. Never extract to disk or dispatch to Office.
use super::{
    Result, Value, bounded, excel, guard_text, invalid, json, limit, pdf,
    openxml::{Package, malformed, parse, related, runs},
};
use std::{io::Cursor, time::{Duration, Instant}};

type Snapshot<'a> = Package<Cursor<&'a [u8]>>;

fn paragraphs(source: &str, root: &str) -> Result<(String,bool)> {
    let document = parse(source,root)?;
    let mut output = String::new();
    for node in document.descendants().filter(|n| n.has_tag_name("p")) {
        let text = runs(node)?;
        if output.len()+text.len()+1 > 192*1024 { return Ok((output,true)) }
        if !output.is_empty(){ output.push('\n'); }
        output.push_str(&text);
    }
    guard_text(&output)?;
    Ok((output,false))
}

fn workbook(mut package: Snapshot<'_>, check:impl Fn()->Result<()>) -> Result<Value> {
    let xml = package.xml("xl/workbook.xml")?;
    let book = parse(&xml,"workbook")?;
    let links = package.xml("xl/_rels/workbook.xml.rels")?;
    let rels = parse(&links,"Relationships")?;
    let shared = excel::shared_strings(&mut package)?;
    let mut sections=Vec::new();
    let mut more=false;
    let mut size=0;
    for node in book.descendants().filter(|n|n.has_tag_name("sheet")){
        check()?;
        if node.attribute("state").unwrap_or("visible")!="visible" { continue; }
        if sections.len()==8 {more=true;break}
        let name=node.attribute("name").ok_or_else(malformed)?;
        guard_text(name)?;
        let target=related(&rels,node,"xl","worksheets")?;
        let source=package.xml(&target)?;
        let sheet=parse(&source,"worksheet")?;
        let (rows,truncated)=excel::preview(&sheet,&shared,&check)?;
        let section=json!({"name":name,"rows":rows});
        size+=serde_json::to_vec(&section).map_err(|_|malformed())?.len();
        if size>super::MAX_OUTPUT-1024 { more=true; break; }
        sections.push(section);
        more|=truncated;
    }
    if sections.is_empty(){return Err(if more {limit()} else {malformed()})}
    bounded(json!({"kind":"excel","sections":sections,"truncated":more}))
}

fn slides(mut package:Snapshot<'_>,check:impl Fn()->Result<()>) -> Result<Value> {
    let xml=package.xml("ppt/presentation.xml")?;
    let doc=parse(&xml,"presentation")?;
    let links=package.xml("ppt/_rels/presentation.xml.rels")?;
    let rels=parse(&links,"Relationships")?;
    let mut sections=Vec::new();
    let mut size=0;
    let mut more=false;
    for node in doc.descendants().filter(|n|n.has_tag_name("sldId")){
        check()?;
        if sections.len()==32 {more=true;break}
        let target=related(&rels,node,"ppt","slides")?;
        let source=package.xml(&target)?;
        let (text,truncated)=paragraphs(&source,"sld")?;
        size+=text.len();
        if size>256*1024 {more=true;break}
        sections.push(json!({"text":text}));
        more|=truncated;
    }
    if sections.is_empty(){return Err(malformed())}
    bounded(json!({"kind":"slides","sections":sections,"truncated":more}))
}

pub(crate) fn git_preview(extension:&str,bytes:&[u8]) -> Result<Value> {
    let start=Instant::now();
    let check=|| if start.elapsed()>Duration::from_secs(5){Err(limit())}else{Ok(())};
    let package=||Package::new(Cursor::new(bytes));
    match extension {
        "pdf" => {
            let (pages,more)=pdf::preview(bytes,check)?;
            let sections:Vec<_>=pages.into_iter().map(|text|json!({"text":text})).collect();
            bounded(json!({"kind":"pdf","sections":sections,"truncated":more}))
        }
        "docx"|"docm"|"dotx" => {
            let (text,more)=paragraphs(&package()?.xml("word/document.xml")?,"document")?;
            bounded(json!({"kind":"word","sections":[{"text":text}],"truncated":more}))
        }
        "xlsx"|"xlsm"|"xltx" => workbook(package()?,check),
        "pptx"|"pptm" => slides(package()?,check),
        _=> Err(invalid("Unsupported document preview")),
    }
}
