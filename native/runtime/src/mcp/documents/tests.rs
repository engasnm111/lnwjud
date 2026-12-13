use super::*;
use crate::{files::WorkspaceFiles, store::Store};
use std::{fs, io::Write};

struct Fixture {
    host: McpHost,
    project: tempfile::TempDir,
    _profile: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "desktop-mcp-http");
        Ok(Self {
            host,
            project,
            _profile: profile,
        })
    }

    fn call(&self, name: &str, input: Value) -> Result<Value> {
        let args = input.as_object().unwrap().clone();
        let (host, policy) = self.host.admit(name, &args)?;
        host.call(name, args, &policy)
    }

    fn package(&self, file: &str, members: &[(&str, &str)]) -> Result<()> {
        let mut archive = zip::ZipWriter::new(fs::File::create(self.project.path().join(file))?);
        for (name, xml) in members {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(xml.as_bytes())?;
        }
        archive.finish().unwrap();
        Ok(())
    }

    fn pdf(&self, file: &str, text: &str) {
        use lopdf::{Document, Object, Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font = doc.add_object(dictionary!{"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Courier","Encoding"=>"WinAnsiEncoding"});
        let content = format!("BT /F1 12 Tf (Item | Qty) Tj ({text}) ' ET");
        let body = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>pages,"Contents"=>body});
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
            "Type"=>"Pages","Count"=>1,"Kids"=>vec![page.into()],
            "Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},
            "MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()]}),
        );
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        doc.trailer.set("Root", catalog);
        doc.save(self.project.path().join(file)).unwrap();
    }
}

const WORD: &str = r#"<w:document xmlns:w="urn:word"><w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>หัวข้อ</w:t></w:r></w:p>
    <w:p><w:r><w:t>First</w:t><w:tab/><w:t>Second</w:t></w:r></w:p>
    </w:body></w:document>"#;

#[test]
fn git_document_previews_use_guarded_bytes_and_distinguish_index_from_disk() -> Result<()> {
    let f = Fixture::new()?;
    let root = f.project.path();
    let repo = git2::Repository::init(root).unwrap();
    let preview = |path:&str, staged:bool| crate::git::desktop_diff(&f.host.files, path.into(), staged);
    f.package("ใหม่.DOCX", &[("word/document.xml", WORD)])?;
    let first = preview("ใหม่.DOCX", false)?;
    assert_eq!(first["newDocument"]["sections"][0]["text"],"หัวข้อ\nFirst\tSecond");
    assert!(first.get("oldDocument").is_none());
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("ใหม่.DOCX")).unwrap();
    index.write().unwrap();
    f.package("ใหม่.DOCX", &[("word/document.xml", &WORD.replace("First","revised"))])?;
    let staged = preview("ใหม่.DOCX", true)?;
    let work = preview("ใหม่.DOCX", false)?;
    assert_eq!(staged["newDocument"], first["newDocument"]);
    assert_eq!(work["oldDocument"], first["newDocument"]);
    assert_eq!(work["newDocument"]["sections"][0]["text"],"หัวข้อ\nrevised\tSecond");
    f.pdf("new.pdf","Git Preview");
    let pdf=preview("new.pdf",false)?;
    assert!(pdf["newDocument"]["sections"][0]["text"].as_str().unwrap().contains("Git Preview"));
    f.package("new.xlsx",&[
        ("xl/workbook.xml",r#"<workbook xmlns:r="urn:r"><sheets><sheet name="สินค้า" r:id="r1"/></sheets></workbook>"#),
        ("xl/_rels/workbook.xml.rels",r#"<Relationships><Relationship Id="r1" Target="/xl/worksheets/sheet1.xml"/></Relationships>"#),
        ("xl/worksheets/sheet1.xml",r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ชา</t></is></c><c r="C1"><f>1+1</f><v>7</v></c></row></sheetData></worksheet>"#),
    ])?;
    let book=preview("new.xlsx",false)?;
    assert_eq!(book["newDocument"]["sections"][0]["name"],"สินค้า");
    assert_eq!(book["newDocument"]["sections"][0]["rows"],json!([["ชา",null,7.0]]));
    for name in ["bad.docx","bad.pdf","bad.xlsx"] {
        fs::write(root.join(name), b"unreadable")?;
        let bad=preview(name,false)?;
        assert_eq!(bad["newDocument"]["error"], "unreadable");
        assert!(bad.get("newContent").is_none());
    }
    Ok(())
}

#[test]
fn merging_word_text_requires_exact_approval_and_a_new_destination() -> Result<()> {
    let f = Fixture::new()?;
    let mut request = json!({"workspaceId":f.host.files.workspace().id,"file_path":"first.docx",
        "merge_paths":["second.docx"],"target_path":"merged.docx"});
    assert!(f.call("docx_merge", request.clone()).is_err());
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    f.package("first.docx", &[("word/document.xml", WORD)])?;
    f.package(
        "second.docx",
        &[("word/document.xml", &WORD.replace("First", "A &amp; B"))],
    )?;
    let plan = f.call("docx_merge", request.clone())?;
    assert_eq!(plan["dryRun"], true);
    assert_eq!(plan["paragraphs"], 4);
    assert!(!f.project.path().join("merged.docx").exists());
    request["dryRun"] = json!(false);
    assert!(f.call("docx_merge", request.clone()).is_err());
    request["userConfirmed"] = json!(true);
    let Err(RuntimeError::ApprovalRequired(id)) = f.call("docx_merge", request.clone()) else {
        panic!("expected approval")
    };
    crate::file_edit::decide(&f.host.store, uuid::Uuid::parse_str(&id).unwrap(), true)?;
    request["approvalId"] = json!(id);
    let mut changed = request.clone();
    changed["merge_paths"] = json!(["first.docx"]);
    assert!(f.call("docx_merge", changed).is_err());
    assert_eq!(
        f.call("docx_merge", request.clone())?["sha256"],
        plan["sha256"]
    );
    let result = f.call(
        "office_convert",
        json!({"source_path":"merged.docx","format":"text"}),
    )?;
    assert!(result["content"].as_str().unwrap().contains("A & B"));
    assert!(f.call("docx_merge", request).is_err());
    Ok(())
}

#[test]
fn converts_in_memory_and_respects_reader_opt_out() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    f.package("sample.docx", &[("word/document.xml", WORD)])?;
    let request = json!({"source_path":"sample.docx","format":"markdown"});
    let output = f.call("office_convert", request.clone())?;
    assert_eq!(output["content"], "# หัวข้อ\n\nFirst\tSecond");
    assert_eq!(output["written"], false);
    assert!(!f.project.path().join("sample.md").exists());
    f.package("items.xlsx",&[
        ("xl/workbook.xml",r#"<workbook xmlns:r="urn:rels"><sheets><sheet name="Data" r:id="r1"/></sheets></workbook>"#),
        ("xl/_rels/workbook.xml.rels",r#"<Relationships><Relationship Id="r1" Target="worksheets/sheet1.xml"/></Relationships>"#),
        ("xl/worksheets/sheet1.xml",r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>=UNTRUSTED</t></is></c><c r="B1" t="inlineStr"><is><t>Tea, coffee</t></is></c></row></sheetData></worksheet>"#),
    ])?;
    let csv = f.call(
        "office_convert",
        json!({"source_path":"items.xlsx","format":"csv","range":"A1:B1"}),
    )?;
    assert_eq!(csv["content"], "\"'=UNTRUSTED\",\"Tea, coffee\"");
    crate::mcp::set_tool_availability(&f.host.store, "office_word", Some(false))?;
    assert!(f.call("office_convert", request).is_err());
    assert!(f.call("office_batch",json!({"dryRun":false,"operations":[{"tool":"office_convert","input":{"source_path":"sample.docx","format":"markdown"}}]})).is_err());
    Ok(())
}

#[test]
fn vcard_and_icalendar_read_local_unfolded_properties_only() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    fs::write(
        f.project.path().join("people.vcf"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Demo\\, Example\r\nEMAIL;TYPE=HOME:demo@exa\r\n mple.invalid\r\nTEL:123\r\nNOTE:omit\r\nEND:VCARD\r\n",
    )?;
    let people = f.call(
        "office_contacts",
        json!({"action":"list_contacts","file_path":"people.vcf"}),
    )?;
    assert_eq!(people["contacts"][0]["name"], "Demo, Example");
    assert_eq!(people["contacts"][0]["emails"][0], "demo@example.invalid");
    assert!(!people.to_string().contains("omit"));
    fs::write(
        f.project.path().join("agenda.ics"),
        "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nSUMMARY:Planning\nDTSTART;TZID=Asia/Bangkok:20261214T103000\nBEGIN:VALARM\nSUMMARY:skip\nEND:VALARM\nEND:VEVENT\nBEGIN:VTODO\nSUMMARY:Draft\nPERCENT-COMPLETE:25\nEND:VTODO\nEND:VCALENDAR\n",
    )?;
    let events = f.call(
        "office_calendar",
        json!({"action":"list_events","file_path":"agenda.ics"}),
    )?;
    assert_eq!(events["total"], 1);
    assert_eq!(events["events"][0]["summary"], "Planning");
    assert_eq!(events["events"][0]["startTimeZone"], "Asia/Bangkok");
    let tasks = f.call(
        "office_tasks",
        json!({"action":"list_tasks","file_path":"agenda.ics"}),
    )?;
    assert_eq!(tasks["total"], 1);
    assert_eq!(tasks["tasks"][0]["summary"], "Draft");
    assert_eq!(tasks["tasks"][0]["percentComplete"], "25");
    fs::write(
        f.project.path().join("bad.vcf"),
        "BEGIN:VCARD\nFN:Incomplete\n",
    )?;
    assert!(
        f.call(
            "office_contacts",
            json!({"action":"list_contacts","file_path":"bad.vcf"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "office_calendar",
            json!({"action":"list_events","file_path":"../outside.ics"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn office_exports_are_scoped_optional_and_never_open_embedded_content() -> Result<()> {
    let f = Fixture::new()?;
    let dir = f.project.path();
    fs::write(
        dir.join("stock.xml"),
        r#"<dataroot><Stock><Name>ชา</Name><Qty>20</Qty></Stock><Stock><Name>กาแฟ</Name><Qty>22</Qty></Stock><Stock><Qty>0</Qty></Stock></dataroot>"#,
    )?;
    let request =
        json!({"action":"read_rows","path":"stock.xml","table":"Stock","start":2,"limit":1});
    assert!(f.call("office_access", request.clone()).is_err());
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    let rows = f.call("office_access", request)?;
    assert_eq!(rows["rows"][0], json!({"Name":"กาแฟ","Qty":"22"}));
    assert_eq!(rows["total"], 3);
    assert_eq!(rows["next"], 3);
    assert_eq!(
        f.call(
            "office_access",
            json!({"action":"list_objects","file":"stock.xml"})
        )?["tables"][0]["rows"],
        3
    );
    for file in ["../stock.xml", "stock.pub"] {
        assert!(
            f.call(
                "office_access",
                json!({"action":"list_objects","path":file})
            )
            .is_err()
        );
    }
    {
        let mut msg = cfb::create(dir.join("local.msg"))?;
        msg.create_stream("__properties_version1.0")?
            .write_all(&[0; 32])?;
        msg.create_stream("__substg1.0_0037001F")?.write_all(
            &"ทดสอบ 42"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )?;
        msg.create_storage("__attach_version1.0_#00000000")?;
        msg.create_stream("__attach_version1.0_#00000000/hidden")?
            .write_all(b"never return this")?;
    }
    let mail = f.call(
        "office_outlook",
        json!({"action":"read_message","path":"local.msg"}),
    )?;
    assert_eq!(mail["subject"], "ทดสอบ 42");
    assert_eq!(mail["attachmentCount"], 1);
    assert!(!mail.to_string().contains("never return this"));
    fs::copy(dir.join("local.msg"), dir.join("wrong.pub"))?;
    assert!(
        f.call(
            "office_publisher",
            json!({"action":"inspect","file":"wrong.pub"})
        )
        .is_err()
    );
    {
        let mut publication = cfb::create(dir.join("book.pub"))?;
        publication
            .create_stream("Contents")?
            .write_all(&[0; 128])?;
        publication.create_storage("Quill")?;
    }
    let book = f.call(
        "office_publisher",
        json!({"action":"inspect","file":"book.pub"}),
    )?;
    assert_eq!(book["contentsBytes"], 128);
    assert_eq!(book["hasQuill"], true);
    assert!(
        f.call(
            "office_outlook",
            json!({"action":"send_message","path":"local.msg"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn project_tasks_and_visio_diagrams_follow_structured_file_references() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    fs::write(
        f.project.path().join("project.xml"),
        r#"<Project xmlns="http://schemas.microsoft.com/project"><Tasks>
        <Task><UID>4</UID><Name>Start</Name></Task>
        <Task><UID>9</UID><Name>Ship</Name><Milestone>1</Milestone><PredecessorLink><PredecessorUID>4</PredecessorUID></PredecessorLink></Task>
        </Tasks></Project>"#,
    )?;
    let tasks = f.call(
        "office_project",
        json!({"action":"list_tasks","file_path":"project.xml","start":2}),
    )?;
    assert_eq!(tasks["total"], 2);
    assert_eq!(tasks["tasks"][0]["milestone"], true);
    assert_eq!(tasks["tasks"][0]["predecessorUids"], json!(["4"]));
    f.package("flow.vsdx",&[
        ("visio/pages/pages.xml",r#"<Pages xmlns:r="urn:rels"><Page Name="Flow" ID="7"><Rel r:id="r3"/></Page></Pages>"#),
        ("visio/pages/_rels/pages.xml.rels",r#"<Relationships><Relationship Id="r3" Target="page3.xml"/></Relationships>"#),
        ("visio/pages/page3.xml",r#"<PageContents><Shapes><Shape ID="3"><Text>Sta<cp IX="1"/>rt</Text><Cell N="Width" V="1.5"/></Shape><Shape ID="5"/></Shapes><Connects><Connect FromSheet="5" ToSheet="3"/></Connects></PageContents>"#),
    ])?;
    let pages = f.call(
        "office_visio",
        json!({"action":"list_pages","file_path":"flow.vsdx"}),
    )?;
    assert_eq!(pages["pages"][0]["name"], "Flow");
    let diagram = f.call(
        "office_visio",
        json!({"action":"read_page","file_path":"flow.vsdx","page":1}),
    )?;
    assert_eq!(diagram["total"], 2);
    assert_eq!(diagram["shapes"][0]["text"], "Start");
    assert_eq!(diagram["shapes"][0]["Width"], 1.5);
    assert_eq!(diagram["connections"][0]["from"], "5");
    Ok(())
}

#[test]
fn office_requires_opt_in_and_checks_all_batch_children() -> Result<()> {
    let f = Fixture::new()?;
    f.package("sample.docx",&[("word/document.xml",WORD),("word/_rels/document.xml.rels",
        r#"<Relationships><Relationship Id="rId1" TargetMode="External" Target="https://example.invalid"/></Relationships>"#)])?;
    assert!(f.call("office_status", json!({})).is_err());
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    assert_eq!(f.call("office_status", json!({}))?["readOnly"], true);
    let inventory = f.call("office", json!({"file_path":"sample.docx"}))?;
    assert_eq!(inventory["externalRelationships"], 1);
    assert!(!inventory.to_string().contains("example.invalid"));
    let headings = f.call(
        "office_word",
        json!({"action":"list_headings","file_path":"sample.docx"}),
    )?;
    assert_eq!(headings["paragraphs"][0]["text"], "หัวข้อ");
    let mut batch = json!({"operations":[{"tool":"office_word","input":{"action":"read_text","path":"sample.docx"}}]});
    let dry = f.call("office_batch", batch.clone())?;
    assert_eq!(dry["executed"], false);
    assert!(!dry.to_string().contains("First"));
    batch["dryRun"] = json!(false);
    let read = f.call("office_batch", batch.clone())?;
    assert_eq!(
        read["results"][0]["result"]["paragraphs"][1]["text"],
        "First\tSecond"
    );
    crate::mcp::set_tool_availability(&f.host.store, "office_word", Some(false))?;
    assert!(f.call("office_batch", batch).is_err());
    assert!(
        f.call(
            "office_batch",
            json!({"operations":[{"tool":"office_batch","input":{}}]})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn xlsx_reads_exact_range_with_cached_values_and_does_not_follow_external_targets() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    let workbook = r#"<workbook xmlns:r="urn:rels"><sheets><sheet name="Orders" r:id="r2"/></sheets></workbook>"#;
    let links =
        r#"<Relationships><Relationship Id="r2" Target="worksheets/sheet2.xml"/></Relationships>"#;
    let cells = r#"<worksheet><dimension ref="Z3:AA4"/><sheetData>
        <row r="3"><c r="Z3" t="s"><v>0</v></c><c r="AA3"><f>1+2</f><v>3</v></c></row>
        <row r="4"><c r="AA4" t="b"><v>1</v></c></row></sheetData></worksheet>"#;
    f.package(
        "orders.xlsx",
        &[
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", links),
            ("xl/worksheets/sheet2.xml", cells),
            (
                "xl/sharedStrings.xml",
                "<sst><si><r><t>สิน</t></r><r><t>ค้า</t></r></si></sst>",
            ),
        ],
    )?;
    let args =
        json!({"action":"read_range","sheet":"Orders","range":"Z3:AA4","file_path":"orders.xlsx"});
    let result = f.call("office_excel", args.clone())?;
    assert_eq!(result["values"], json!([["สินค้า", 3.0], [null, true]]));
    assert_eq!(result["formulaCount"], 1);
    assert_eq!(result["cachedValuesOnly"], true);
    for range in ["A0", "XFE1", "B1:A1", "A1:ZZ9999"] {
        let mut changed = args.clone();
        changed["range"] = json!(range);
        assert!(f.call("office_excel", changed).is_err());
    }
    f.package("orders.xlsx",&[("xl/workbook.xml",workbook),("xl/_rels/workbook.xml.rels",
        r#"<Relationships><Relationship Id="r2" TargetMode="External" Target="worksheets/sheet2.xml"/></Relationships>"#),("xl/worksheets/sheet2.xml",cells)])?;
    assert!(f.call("office_excel", args).is_err());
    Ok(())
}

#[test]
fn powerpoint_uses_relationship_order_and_explicit_slide_numbers() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    f.package("deck.pptx",&[
        ("ppt/presentation.xml",r#"<presentation xmlns:r="urn:rels"><sldIdLst><sldId id="201" r:id="r2"/><sldId id="200" r:id="r1"/></sldIdLst></presentation>"#),
        ("ppt/_rels/presentation.xml.rels",r#"<Relationships><Relationship Id="r1" Target="slides/slide1.xml"/><Relationship Id="r2" Target="/ppt/slides/slide2.xml"/></Relationships>"#),
        ("ppt/slides/slide1.xml","<sld><p><t>Last</t></p></sld>"),
        ("ppt/slides/slide2.xml","<sld><p><t>First</t></p><p><t>Text</t></p></sld>"),
    ])?;
    let titles = f.call(
        "office_powerpoint",
        json!({"action":"list_slides","file_path":"deck.pptx"}),
    )?;
    assert_eq!(titles["slides"][0]["title"], "First");
    let outline = f.call(
        "office_ppt",
        json!({"action":"read","file_path":"deck.pptx"}),
    )?;
    assert_eq!(outline["slides"][0]["text"], "First\nText");
    let second = f.call(
        "office_powerpoint",
        json!({"action":"read_slide","file_path":"deck.pptx","slide":2}),
    )?;
    assert_eq!(second["slides"][0]["text"], "Last");
    Ok(())
}

#[test]
fn pdf_reads_real_content_and_compares_page_text_with_no_office_or_process() -> Result<()> {
    let f = Fixture::new()?;
    f.pdf("one.pdf", "Tea | 1");
    f.pdf("two.pdf", "Tea | 2");
    let inspect = f.call("inspect_pdf", json!({"file_path":"one.pdf"}))?;
    assert_eq!(inspect["pages"], 1);
    assert!(inspect["preview"].as_str().unwrap().contains("Tea | 1"));
    let tables = f.call("pdf_extract_tables", json!({"path":"two.pdf"}))?;
    assert_eq!(tables["tables"][0]["rows"][1], json!(["Tea", "2"]));
    let diff = f.call(
        "compare_pdf_pages",
        json!({"baseline_path":"one.pdf","actual_path":"two.pdf"}),
    )?;
    assert_eq!(diff["pageCountEqual"], true);
    assert_eq!(diff["equal"], false);
    assert!(
        f.call("inspect_pdf", json!({"file_path":"one.pdf","max_pages":17}))
            .is_err()
    );
    assert!(
        f.call("inspect_pdf", json!({"file_path":"one.pdf","start_page":2}))
            .is_err()
    );
    Ok(())
}

#[test]
fn readers_reject_wrong_scope_secrets_and_stale_requests() -> Result<()> {
    let f = Fixture::new()?;
    optional_tools::set_enabled(&f.host.store, Provider::Office, true)?;
    let credential = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let xml = WORD
        .replace("First", "sk-proj-")
        .replace("<w:tab/>", "")
        .replace("Second", "abcdefghijklmnopqrstuvwxyz123456");
    f.package("private.docx", &[("word/document.xml", &xml)])?;
    f.pdf("sample.pdf", credential);
    let secret = f
        .call(
            "office_word",
            json!({"file_path":"private.docx","action":"read_text"}),
        )
        .unwrap_err();
    assert!(matches!(
        secret,
        RuntimeError::WorkspaceRead { .. } | RuntimeError::Denied(_)
    ));
    assert!(
        f.call("inspect_pdf", json!({"file_path":"sample.pdf"}))
            .is_err()
    );
    assert!(
        f.call(
            "office_word",
            json!({"file_path":"private.docx","action":"inspect","workspaceId":"other"})
        )
        .is_err()
    );
    assert!(
        f.call(
            "office_word",
            json!({"file_path":"../private.docx","action":"inspect"})
        )
        .is_err()
    );
    f.host.cancelled.store(true, Ordering::Release);
    assert!(f.call("office_status", json!({})).is_err());
    Ok(())
}
