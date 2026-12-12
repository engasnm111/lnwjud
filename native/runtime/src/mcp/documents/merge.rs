//! Deterministic text-only DOCX merge. Rebuild a minimal package from guarded
//! text runs so an input cannot carry active fields, macros or relationships.
use super::*;
use crate::file_edit::{self, operations};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Merge {
    #[serde(rename = "workspaceId")]
    workspace_id: String,
    file_path: String,
    merge_paths: Vec<String>,
    target_path: String,
    #[serde(rename = "dryRun")]
    dry_run: Option<bool>,
    #[serde(rename = "userConfirmed")]
    user_confirmed: Option<bool>,
    #[serde(rename = "approvalId")]
    approval_id: Option<String>,
}
const HEADER: &str = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#;
const TYPES: &str = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
const RELS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;

fn encode(xml: &str) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in [
        ("[Content_Types].xml", TYPES),
        ("_rels/.rels", RELS),
        ("word/document.xml", xml),
    ] {
        let options =
            zip::write::SimpleFileOptions::default().last_modified_time(zip::DateTime::default());
        zip.start_file(name, options)
            .map_err(|_| RuntimeError::Unavailable)?;
        zip.write_all(text.as_bytes())?;
    }
    Ok(zip
        .finish()
        .map_err(|_| RuntimeError::Unavailable)?
        .into_inner())
}
pub(super) fn run(read: &Read<'_>, req: Merge) -> Result<Value> {
    let host = read.host;
    host.check_workspace(Some(&req.workspace_id))?;
    if !(1..=7).contains(&req.merge_paths.len())
        || !req.target_path.to_ascii_lowercase().ends_with(".docx")
        || file_edit::protected_path(&req.target_path)
    {
        return Err(invalid(
            "Select two to eight DOCX inputs and a new project-relative .docx output",
        ));
    }
    let target = operations::path_in_project(&host.files, Path::new(&req.target_path))?;
    operations::destination_free(&host.files, &target)?;
    let mut xml = String::from(HEADER);
    let mut paragraphs = 0usize;
    let mut sources = Vec::new();
    for path in std::iter::once(&req.file_path).chain(&req.merge_paths) {
        host.admit(
            "office_word",
            &Map::from_iter([
                ("workspaceId".into(), json!(req.workspace_id)),
                ("file_path".into(), json!(path)),
                ("action".into(), json!("read_text")),
            ]),
        )?;
        let mut pkg = openxml::Package::new(read.open(path, &["docx"], openxml::MAX_FILE)?)?;
        let original = pkg.xml("word/document.xml")?;
        let doc = openxml::parse(&original, "document")?;
        let body = doc
            .root_element()
            .children()
            .find(|node| node.has_tag_name("body"))
            .ok_or_else(openxml::malformed)?;
        let before = paragraphs;
        for p in body.descendants().filter(|node| node.has_tag_name("p")) {
            read.check()?;
            let text = openxml::runs(p)?;
            let escaped = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('\t', "</w:t><w:tab/><w:t xml:space=\"preserve\">")
                .replace('\n', "</w:t><w:br/><w:t xml:space=\"preserve\">");
            xml.push_str("<w:p><w:r><w:t xml:space=\"preserve\">");
            xml.push_str(&escaped);
            xml.push_str("</w:t></w:r></w:p>");
            paragraphs += 1;
            if paragraphs > 4096 || xml.len() > 2 * 1024 * 1024 {
                return Err(limit());
            }
        }
        if before == paragraphs {
            return Err(invalid("Each input must have readable paragraphs"));
        }
        sources.push(
            json!({"file":path,"documentSha256":hex::encode(Sha256::digest(original.as_bytes()))}),
        );
    }
    xml.push_str("</w:body></w:document>");
    let bytes = encode(&xml)?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let dry = req.dry_run.unwrap_or(true);
    let plan = json!({"sources":sources,"target":target,"sha256":digest,"paragraphs":paragraphs,
        "mode":"text_only","formattingPreserved":false,"dryRun":dry,"applied":!dry});
    if !dry {
        if !crate::store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
            if req.user_confirmed != Some(true) {
                return Err(RuntimeError::Denied(
                    "Confirm the text-only DOCX merge".into(),
                ));
            }
            let binding = hex::encode(Sha256::digest(plan.to_string()));
            file_edit::authorize_action(
                &host.store,
                &req.workspace_id,
                host.actor,
                "docx_merge",
                &req.target_path,
                &binding,
                req.approval_id.as_deref(),
            )?;
        }
        read.check()?;
        operations::publish_document(&host.files, &target, &bytes)?;
    }
    Ok(plan)
}
