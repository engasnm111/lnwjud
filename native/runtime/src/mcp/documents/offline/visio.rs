use super::*;
use openxml::{Package, malformed, parse, related};

pub(super) fn run(read: &Read<'_>, req: VisioRequest, preflight: bool) -> Result<Value> {
    read.host.check_workspace(req.workspace_id.as_deref())?;
    let select = Selection::new(req.start, req.limit)?;
    let page = match (req.action, req.page) {
        (VisioAction::ListPages, None) => None,
        (VisioAction::ReadPage, Some(n @ 1..=1024)) => Some(n),
        _ => return Err(invalid("Supply a one-based page for read_page only")),
    };
    let file = read.open(&req.file_path, &["vsdx"], openxml::MAX_FILE)?;
    if preflight {
        return Ok(json!({"admitted":true,"executed":false}));
    }
    let mut package = Package::new(file)?;
    let index = package.xml("visio/pages/pages.xml")?;
    let pages = parse(&index, "Pages")?;
    let pages: Vec<_> = pages
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("Page"))
        .collect();
    if pages.len() > 1024 {
        return Err(limit());
    }
    let describe = |i: usize, node: &roxmltree::Node<'_, '_>| {
        json!({
            "page":i+1,"id":node.attribute("ID"),"name":node.attribute("Name").or_else(||node.attribute("NameU")),
            "background":matches!(node.attribute("Background"),Some("1"|"true"))
        })
    };
    let Some(number) = page else {
        let rows = pages
            .iter()
            .enumerate()
            .skip(select.offset)
            .take(select.count)
            .map(|(i, n)| describe(i, n))
            .collect();
        return Ok(select.output("pages", pages.len(), rows));
    };
    let chosen = pages
        .get(number - 1)
        .ok_or_else(|| invalid("Requested Visio page not found"))?;
    let target = chosen
        .children()
        .find(|n| n.has_tag_name("Rel"))
        .ok_or_else(malformed)?;
    let rels = package.xml("visio/pages/_rels/pages.xml.rels")?;
    let member = related(&parse(&rels, "Relationships")?, target, "visio/pages", "")?;
    let contents = package.xml(&member)?;
    let page = parse(&contents, "PageContents")?;
    let mut total = 0;
    let mut rows = Vec::new();
    for node in page.descendants().filter(|n| n.has_tag_name("Shape")) {
        read.check()?;
        total += 1;
        if !select.includes(total - 1) {
            continue;
        }
        let mut shape = json!({"id":node.attribute("ID"),"name":node.attribute("Name").or_else(||node.attribute("NameU")),
            "kind":node.attribute("Type"),"master":node.attribute("Master")});
        for field in node.children().filter(roxmltree::Node::is_element) {
            match field.tag_name().name() {
                "Text" => {
                    let text: String = field
                        .descendants()
                        .filter(roxmltree::Node::is_text)
                        .filter_map(|n| n.text())
                        .collect();
                    guard_text(&text)?;
                    shape["text"] = json!(text);
                }
                "Cell" => {
                    if let Some(key @ ("PinX" | "PinY" | "Width" | "Height")) = field.attribute("N")
                        && let Some(number) = field
                            .attribute("V")
                            .and_then(|v| v.parse::<f64>().ok())
                            .filter(|n| n.is_finite())
                    {
                        shape[key] = json!(number);
                    }
                }
                _ => {}
            }
        }
        rows.push(shape);
    }
    let connections:Vec<_>=page.descendants().filter(|n|n.has_tag_name("Connect")).take(513)
        .map(|n|json!({"from":n.attribute("FromSheet"),"to":n.attribute("ToSheet"),"cell":n.attribute("FromCell")})).collect();
    let mut output = select.output("shapes", total, rows);
    output["page"] = describe(number - 1, chosen);
    output["connectionsTruncated"] = json!(connections.len() > 512);
    output["connections"] = Value::Array(connections.into_iter().take(512).collect());
    Ok(output)
}
