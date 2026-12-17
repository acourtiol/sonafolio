//! Read only the main Word story or the ordered PowerPoint slide text.
//! Never extract archive paths to disk, resolve external references or execute macros.
use super::{DocumentPage, MAX_EXTRACTED_TEXT_BYTES, MAX_PDF_PAGES, MAX_SOURCE_BYTES, invalid};
use std::collections::HashMap;
use std::io::{self, Cursor, Read};
use zip::ZipArchive;

struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    remaining: usize,
}
impl Package<'_> {
    fn part(&mut self, name: &str) -> io::Result<String> {
        let file = self
            .archive
            .by_name(name)
            .map_err(|_| invalid("Missing Office document part."))?;
        let limit = self.remaining.min(MAX_EXTRACTED_TEXT_BYTES);
        let mut xml = String::new();
        file.take(limit as u64 + 1).read_to_string(&mut xml)?;
        if xml.len() > limit {
            return Err(invalid("Office XML exceeds the import limit."));
        }
        self.remaining -= xml.len();
        Ok(xml)
    }
    fn slides(&mut self) -> io::Result<Vec<String>> {
        let relationships = self.part("ppt/_rels/presentation.xml.rels")?;
        let relationships = parse(&relationships)?;
        let mut parts = HashMap::new();
        for rel in relationships
            .descendants()
            .filter(|n| n.has_tag_name("Relationship"))
        {
            if rel.attribute("TargetMode") == Some("External") {
                continue;
            }
            if let (Some(id), Some(path)) = (rel.attribute("Id"), rel.attribute("Target")) {
                let key = path.strip_prefix("/ppt/").unwrap_or(path);
                if key.starts_with("slides/slide") && key.ends_with(".xml") && !key.contains("..") {
                    parts.insert(id, format!("ppt/{key}"));
                }
            }
        }
        let order = self.part("ppt/presentation.xml")?;
        let doc = parse(&order)?;
        let mut files = vec![];
        for slide in doc.descendants().filter(|n| {
            n.has_tag_name("sldId") && n.parent().is_some_and(|p| p.has_tag_name("sldIdLst"))
        }) {
            if files.len() >= MAX_PDF_PAGES {
                return Err(invalid("Too many slides."));
            }
            let part = slide
                .attributes()
                .find(|a| a.name() == "id" && a.namespace().is_some())
                .and_then(|a| parts.get(a.value()))
                .ok_or_else(|| invalid("Invalid slide relationship."))?;
            files.push(part.clone());
        }
        Ok(files)
    }
}
fn parse(xml: &str) -> io::Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 200_000,
            ..Default::default()
        },
    )
    .map_err(|_| invalid("Invalid Office XML."))
}
pub(super) fn extract(bytes: &[u8], slides: bool) -> io::Result<Vec<DocumentPage>> {
    let archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid("Invalid Office archive."))?;
    let mut pkg = Package {
        archive,
        remaining: MAX_SOURCE_BYTES,
    };
    let files = if slides {
        pkg.slides()?
    } else {
        vec!["word/document.xml".into()]
    };
    let mut pages = vec![];
    let mut total = 0;
    for (index, path) in files.iter().enumerate() {
        let xml = pkg.part(path)?;
        let doc = parse(&xml)?;
        let mut text = String::new();
        for node in doc.descendants().filter(roxmltree::Node::is_element) {
            match node.tag_name().name() {
                "t" => text.push_str(node.text().unwrap_or_default()),
                "tab" => text.push(' '),
                "p" | "br" => text.push('\n'),
                _ => {}
            }
        }
        let text = text.trim();
        total += text.len();
        if total > MAX_EXTRACTED_TEXT_BYTES {
            return Err(invalid("Too much Office document text."));
        }
        if !text.is_empty() {
            pages.push(DocumentPage {
                page_number: index as u32 + 1,
                text: text.into(),
            });
        }
    }
    if pages.is_empty() {
        return Err(invalid("No readable Office text."));
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn package(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, xml) in parts {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(xml.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }
    #[test]
    fn word_text_excludes_metadata_and_instructions() {
        let data = package(&[
            (
                "word/document.xml",
                "<document><p><t>Été &amp; </t><t>hiver</t><instrText>ignore</instrText></p></document>",
            ),
            ("docProps/core.xml", "<t>private</t>"),
        ]);
        assert_eq!(extract(&data, false).unwrap()[0].text, "Été & hiver");
        assert!(extract(&data, true).is_err());
    }
    #[test]
    fn slides_use_visible_order_and_preserve_numbering_across_image_only_slides() {
        let data = package(&[
            (
                "ppt/presentation.xml",
                r#"<sldIdLst xmlns:r="urn:rel"><sldId r:id="b"/><sldId r:id="a"/></sldIdLst>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="a" Target="slides/slide1.xml"/><Relationship Id="b" Target="slides/slide2.xml"/></Relationships>"#,
            ),
            ("ppt/slides/slide1.xml", "<p><t>Budget</t></p>"),
            ("ppt/slides/slide2.xml", "<p/>"),
        ]);
        let pages = extract(&data, true).unwrap();
        assert_eq!(pages[0].page_number, 2);
        assert_eq!(pages[0].text, "Budget");
    }
}
