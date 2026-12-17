use super::{ExportDocument, PaperSize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const COPY_BUFFER_SIZE: usize = 1024 * 1024;
const ZIP64_LIMIT: u64 = 4_294_967_295;

pub(super) fn write_session_archive(
    out: &mut File,
    session: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut archive = ZipWriter::new(out);
    add_session_folder(&mut archive, session, "", cancelled)?;
    super::check_cancelled(cancelled)?;
    archive.finish().map_err(zip_error)?;
    Ok(())
}

/// Add one filtered session tree to an existing ZIP writer under a caller-validated folder prefix.
pub(super) fn add_session_folder<W: Write + io::Seek>(
    archive: &mut ZipWriter<W>,
    session: &Path,
    prefix: &str,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let mut files = Vec::new();
    if session.is_dir() {
        let root = session.canonicalize()?;
        collect_files(&root, &root, &mut files)?;
        files.sort_by(|left, right| left.0.cmp(&right.0));
    }

    let mut buffer = vec![0; COPY_BUFFER_SIZE];
    for (name, path, stamp) in files {
        super::check_cancelled(cancelled)?;
        let compression = if is_precompressed(&name) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        archive
            .start_file(
                format!("{prefix}{name}"),
                SimpleFileOptions::default()
                    .compression_method(compression)
                    .large_file(stamp.length >= ZIP64_LIMIT),
            )
            .map_err(zip_error)?;

        copy_file(
            &mut open_archive_file(&path, &stamp, session)?,
            archive,
            &mut buffer,
            cancelled,
        )?;
    }
    super::check_cancelled(cancelled)?;
    Ok(())
}

pub(super) fn copy_retained_track(
    out: &mut File,
    session: &Path,
    path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let stamp = FileStamp::from_metadata(&fs::symlink_metadata(path)?);
    let mut source = open_archive_file(path, &stamp, session)?;
    copy_file(&mut source, out, &mut vec![0; COPY_BUFFER_SIZE], cancelled)?;
    if out.metadata()?.len() != stamp.length || !stamp.matches(&source.metadata()?) {
        return Err(invalid_data("Audio track changed during the export"));
    }
    Ok(())
}

fn copy_file(
    source: &mut File,
    out: &mut impl Write,
    buffer: &mut [u8],
    cancelled: &AtomicBool,
) -> io::Result<()> {
    loop {
        super::check_cancelled(cancelled)?;
        let count = source.read(buffer)?;
        if count == 0 {
            return Ok(());
        }
        out.write_all(&buffer[..count])?;
    }
}

fn collect_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<(String, PathBuf, FileStamp)>,
) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid_data("Archive path is not valid UTF-8"))?;
        if private_component(name) {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || is_windows_reparse_point(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            collect_files(root, &path, files)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| invalid_data("Archive entry escaped the notebook folder"))?;
            let archive_name = zip_path(relative)?;
            if excluded_path(&archive_name) {
                continue;
            }
            files.push((archive_name, path, FileStamp::from_metadata(&metadata)));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct FileStamp {
    length: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    attributes: u32,
}

impl FileStamp {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Self {
            length: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(windows)]
            attributes: metadata.file_attributes(),
        }
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        self.length == metadata.len() && self.modified == metadata.modified().ok() && {
            #[cfg(unix)]
            {
                self.device == metadata.dev() && self.inode == metadata.ino()
            }
            #[cfg(windows)]
            {
                self.attributes == metadata.file_attributes()
            }
            #[cfg(not(any(unix, windows)))]
            {
                true
            }
        }
    }
}

fn open_archive_file(path: &Path, stamp: &FileStamp, root: &Path) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || is_windows_reparse_point(&before) || !stamp.matches(&before) {
        return Err(invalid_data(
            "Archive source changed while it was being read",
        ));
    }
    let root = root.canonicalize()?;
    if !path.canonicalize()?.starts_with(&root) {
        return Err(invalid_data("Archive source escaped the notebook folder"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    set_no_follow(&mut options);
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || is_windows_reparse_point(&opened) || !stamp.matches(&opened) {
        return Err(invalid_data(
            "Archive source changed while it was being read",
        ));
    }
    if !path.canonicalize()?.starts_with(&root) {
        return Err(invalid_data("Archive source escaped the notebook folder"));
    }
    Ok(file)
}

#[cfg(unix)]
fn set_no_follow(options: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW);
}

#[cfg(windows)]
fn set_no_follow(options: &mut fs::OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

#[cfg(not(any(unix, windows)))]
fn set_no_follow(_: &mut fs::OpenOptions) {}

fn private_component(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("notebook")
}

fn excluded_path(name: &str) -> bool {
    name.rsplit('/').next().is_some_and(|file| {
        file.eq_ignore_ascii_case("embeddings.json")
            || file.eq_ignore_ascii_case("speaker-hints.json")
            || file.to_ascii_lowercase().ends_with(".tmp")
    })
}

fn is_precompressed(name: &str) -> bool {
    let extension = name.rsplit('.').next().unwrap_or("");
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "flac"
            | "wav"
            | "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "opus"
            | "mp4"
            | "mkv"
            | "mov"
            | "webm"
            | "zip"
            | "jpg"
            | "jpeg"
            | "png"
    )
}

fn zip_path(path: &Path) -> io::Result<String> {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                let name = value
                    .to_str()
                    .ok_or_else(|| invalid_data("Archive path is not valid UTF-8"))?;
                if name.contains(['\\', ':']) || name.chars().any(char::is_control) {
                    return Err(invalid_data(
                        "Archive entry cannot be shared across Windows and macOS",
                    ));
                }
                components.push(name);
            }
            _ => return Err(invalid_data("Archive path contains an unsafe component")),
        }
    }
    if components.is_empty() {
        return Err(invalid_data("Archive entry has an empty name"));
    }
    Ok(components.join("/"))
}

#[cfg(windows)]
fn is_windows_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_: &fs::Metadata) -> bool {
    false
}

pub(super) fn write_docx(
    out: &mut File,
    document: &ExportDocument,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    validate_document(document)?;
    let (page_width, page_height) = match document.paper {
        PaperSize::A4 => (11_906, 16_838),
        PaperSize::Letter => (12_240, 15_840),
    };
    let title = xml_text(&document.title);
    let body = document_body(document, cancelled)?;
    let header = header_xml(document)?;
    let footer = footer_xml(&document.title)?;
    let section = format!(
        "<w:sectPr><w:headerReference w:type=\"default\" r:id=\"rId2\"/><w:footerReference w:type=\"default\" r:id=\"rId3\"/><w:pgSz w:w=\"{page_width}\" w:h=\"{page_height}\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/><w:lnNumType w:countBy=\"1\" w:restart=\"newPage\"/></w:sectPr>"
    );
    let main = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><w:body>{body}{section}</w:body></w:document>"
    );
    let core = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>{title}</dc:title><dc:creator>Sonafolio</dc:creator></cp:coreProperties>"
    );

    let mut archive = ZipWriter::new(out);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    write_package_entry(
        &mut archive,
        "[Content_Types].xml",
        content_types(),
        options,
    )?;
    write_package_entry(
        &mut archive,
        "_rels/.rels",
        package_relationships(),
        options,
    )?;
    write_package_entry(&mut archive, "docProps/core.xml", &core, options)?;
    write_package_entry(&mut archive, "word/document.xml", &main, options)?;
    write_package_entry(&mut archive, "word/styles.xml", styles_xml(), options)?;
    write_package_entry(&mut archive, "word/header1.xml", &header, options)?;
    write_package_entry(&mut archive, "word/footer1.xml", &footer, options)?;
    write_package_entry(
        &mut archive,
        "word/_rels/document.xml.rels",
        document_relationships(),
        options,
    )?;
    super::check_cancelled(cancelled)?;
    archive.finish().map_err(zip_error)?;
    Ok(())
}

fn document_body(document: &ExportDocument, cancelled: &AtomicBool) -> io::Result<String> {
    let mut body = String::new();
    body.push_str(&paragraph(&document.title, "Title", true));
    for metadata in &document.metadata {
        super::check_cancelled(cancelled)?;
        body.push_str(&paragraph(metadata, "Metadata", false));
    }
    if let Some(banner) = &document.banner {
        body.push_str(&paragraph(banner, "Notice", true));
    }
    if !document.summary.is_empty() {
        body.push_str(&paragraph("Assistant summary", "Heading1", true));
        for line in &document.summary {
            super::check_cancelled(cancelled)?;
            body.push_str(&paragraph(line, "Summary", false));
        }
    }
    if !document.disclaimer.is_empty() {
        body.push_str(&paragraph(&document.disclaimer, "Notice", false));
    }
    for text in &document.paragraphs {
        super::check_cancelled(cancelled)?;
        body.push_str(&paragraph(text, "Normal", false));
    }
    for line in &document.lines {
        super::check_cancelled(cancelled)?;
        let stamp = line
            .stamp
            .as_deref()
            .map_or_else(String::new, |stamp| format!("[{}] ", xml_text(stamp)));
        if let Some(speaker) = &line.speaker {
            let stamp = if stamp.is_empty() {
                String::new()
            } else {
                format!("<w:r><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">{stamp}</w:t></w:r>")
            };
            let name = format!(
                "{}{}",
                xml_text(speaker),
                if line.continued { " (cont'd)" } else { "" }
            );
            body.push_str(&format!(
                "<w:p><w:pPr><w:pStyle w:val=\"TranscriptTurn\"/></w:pPr>{stamp}<w:r><w:rPr><w:rStyle w:val=\"TranscriptSpeaker\"/></w:rPr><w:t xml:space=\"preserve\">{name}</w:t></w:r><w:r><w:t>:</w:t></w:r><w:r><w:tab/></w:r>{}</w:p>",
                text_runs(&line.text)
            ));
        } else {
            body.push_str(&format!(
                "<w:p><w:pPr><w:suppressLineNumbers/></w:pPr><w:r><w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\">{stamp}[{}]</w:t></w:r></w:p>",
                xml_text(&line.text)
            ));
        }
    }
    Ok(body)
}

fn paragraph(text: &str, style: &str, bold: bool) -> String {
    let bold = if bold { "<w:b/>" } else { "" };
    format!(
        "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/><w:suppressLineNumbers/></w:pPr><w:r><w:rPr>{bold}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_text(text)
    )
}

fn text_runs(text: &str) -> String {
    let mut result = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if index != 0 {
            result.push_str("<w:r><w:br/></w:r>");
        }
        result.push_str(&format!(
            "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>",
            xml_text(line)
        ));
    }
    result
}

fn header_xml(document: &ExportDocument) -> io::Result<String> {
    let mut paragraphs = String::new();
    if let Some(banner) = &document.banner {
        paragraphs.push_str(&paragraph(banner, "Notice", true));
    }
    paragraphs.push_str(&format!(
        "<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"4\"/></w:pBdr><w:tabs><w:tab w:val=\"right\" w:pos=\"9360\"/></w:tabs></w:pPr><w:r><w:t>{}</w:t></w:r><w:r><w:tab/></w:r><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText xml:space=\"preserve\"> STYLEREF &quot;Transcript Speaker&quot; </w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"separate\"/></w:r><w:r><w:rPr><w:caps/></w:rPr><w:t></w:t></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:p>",
        xml_text(&document.running_head)
    ));
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:hdr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">{paragraphs}</w:hdr>"
    ))
}

fn footer_xml(title: &str) -> io::Result<String> {
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:ftr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:p><w:pPr><w:tabs><w:tab w:val=\"right\" w:pos=\"9360\"/></w:tabs></w:pPr><w:r><w:t>{}</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>Page </w:t></w:r>{}<w:r><w:t> of </w:t></w:r>{}</w:p></w:ftr>",
        xml_text(title),
        field("PAGE"),
        field("NUMPAGES")
    ))
}

fn field(name: &str) -> String {
    format!(
        "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText xml:space=\"preserve\"> {name} </w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"separate\"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
    )
}

fn styles_xml() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Arial\" w:hAnsi=\"Arial\"/><w:sz w:val=\"22\"/></w:rPr></w:rPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"Title\"><w:name w:val=\"Title\"/><w:basedOn w:val=\"Normal\"/><w:rPr><w:b/><w:sz w:val=\"32\"/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:rPr><w:b/><w:sz w:val=\"28\"/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Metadata\"><w:name w:val=\"Metadata\"/><w:basedOn w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"Notice\"><w:name w:val=\"Notice\"/><w:basedOn w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"Summary\"><w:name w:val=\"Summary\"/><w:basedOn w:val=\"Normal\"/></w:style><w:style w:type=\"paragraph\" w:styleId=\"TranscriptTurn\"><w:name w:val=\"Transcript Turn\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:tabs><w:tab w:val=\"left\" w:pos=\"2200\"/></w:tabs><w:spacing w:after=\"120\"/><w:ind w:left=\"2200\" w:hanging=\"2200\"/></w:pPr></w:style><w:style w:type=\"character\" w:styleId=\"TranscriptSpeaker\"><w:name w:val=\"Transcript Speaker\"/><w:rPr><w:b/><w:caps/></w:rPr></w:style></w:styles>"
}

fn content_types() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/><Override PartName=\"/word/header1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/><Override PartName=\"/word/footer1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/><Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/></Types>"
}

fn package_relationships() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/></Relationships>"
}

fn document_relationships() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header\" Target=\"header1.xml\"/><Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"footer1.xml\"/></Relationships>"
}

fn write_package_entry(
    archive: &mut ZipWriter<&mut File>,
    name: &str,
    contents: &str,
    options: SimpleFileOptions,
) -> io::Result<()> {
    archive.start_file(name, options).map_err(zip_error)?;
    archive.write_all(contents.as_bytes())
}

fn validate_document(document: &ExportDocument) -> io::Result<()> {
    for value in std::iter::once(&document.title)
        .chain(std::iter::once(&document.running_head))
        .chain(document.metadata.iter())
        .chain(document.banner.iter())
        .chain(document.summary.iter())
        .chain(document.paragraphs.iter())
        .chain(std::iter::once(&document.disclaimer))
        .chain(document.lines.iter().flat_map(|line| {
            [line.speaker.as_ref(), line.stamp.as_ref(), Some(&line.text)]
                .into_iter()
                .flatten()
        }))
    {
        if !value.chars().all(valid_xml_character) {
            return Err(invalid_data(
                "Export text contains a character that XML cannot represent",
            ));
        }
    }
    Ok(())
}

fn valid_xml_character(character: char) -> bool {
    matches!(character, '\u{9}' | '\u{a}' | '\u{d}')
        || ('\u{20}'..='\u{d7ff}').contains(&character)
        || ('\u{e000}'..='\u{fffd}').contains(&character)
        || ('\u{10000}'..='\u{10ffff}').contains(&character)
}

fn xml_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    io::Error::other(error)
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    use zip::ZipArchive;

    #[test]
    fn archive_streams_ordinary_files_and_excludes_private_or_linked_content() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir_all(source.path().join("versions/v2")).unwrap();
        fs::create_dir(source.path().join("notebook")).unwrap();
        fs::write(source.path().join("session.json"), br#"{"id":"s"}"#).unwrap();
        fs::write(source.path().join("audio.wav"), vec![3; 128]).unwrap();
        fs::write(source.path().join("versions/v2/transcript.jsonl"), "turn").unwrap();
        fs::write(source.path().join("embeddings.json"), "private").unwrap();
        fs::write(source.path().join("notebook/notes.json"), "personal").unwrap();
        fs::write(source.path().join("notes.tmp"), "temporary").unwrap();
        fs::write(source.path().join(".sonafolio-session.lock"), "private").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("session.json", source.path().join("linked.json")).unwrap();

        let output_dir = tempfile::tempdir().unwrap();
        let path = output_dir.path().join("archive.zip");
        let mut output = File::create(&path).unwrap();
        write_session_archive(&mut output, source.path(), &AtomicBool::new(false)).unwrap();
        drop(output);
        let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let names = (0..archive.len())
            .map(|index| {
                archive
                    .by_index(index)
                    .unwrap()
                    .name()
                    .unwrap()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["audio.wav", "session.json", "versions/v2/transcript.jsonl"]
        );
        assert_eq!(
            archive.by_name("audio.wav").unwrap().compression(),
            zip::CompressionMethod::Stored
        );
    }

    #[test]
    fn archive_cancellation_does_not_add_any_private_or_staging_files() {
        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join("session.json"), "{}").unwrap();
        let path = source.path().join("archive.zip");
        let mut output = File::create(path).unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            write_session_archive(&mut output, source.path(), &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn word_package_contains_line_numbering_running_speaker_and_xml_escaped_text() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("transcript.docx");
        let mut file = File::create(&path).unwrap();
        let document = ExportDocument {
            paragraphs: Vec::new(),
            title: "A < title & review".into(),
            running_head: "Matter & date".into(),
            metadata: vec!["Matter(s): Review".into()],
            banner: Some("EXCERPT — selected turns".into()),
            summary: vec!["A summary".into()],
            disclaimer: "Generated by automatic speech recognition.".into(),
            lines: vec![
                super::super::ExportLine {
                    speaker: Some("Alex".into()),
                    stamp: Some("00:00:01".into()),
                    continued: false,
                    text: "A < B & C\nsecond line".into(),
                },
                super::super::ExportLine {
                    speaker: None,
                    stamp: Some("00:00:02".into()),
                    continued: false,
                    text: "Recording event".into(),
                },
            ],
            paper: PaperSize::A4,
        };
        write_docx(&mut file, &document, &AtomicBool::new(false)).unwrap();
        drop(file);
        let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let main = read_entry(&mut archive, "word/document.xml");
        let header = read_entry(&mut archive, "word/header1.xml");
        let styles = read_entry(&mut archive, "word/styles.xml");
        let section = main.find("<w:sectPr>").unwrap();
        assert!(main[section..].contains("w:restart=\"newPage\""));
        assert_eq!(main.matches("w:suppressLineNumbers").count(), 7);
        assert!(main.contains("A &lt; B &amp; C"));
        assert!(main.contains("<w:t xml:space=\"preserve\">[00:00:01] </w:t>"));
        assert!(main.contains("[00:00:02] [Recording event]"));
        assert!(header.contains("STYLEREF &quot;Transcript Speaker&quot;"));
        assert!(header.contains("EXCERPT — selected turns"));
        assert!(styles.contains("w:type=\"character\" w:styleId=\"TranscriptSpeaker\""));
        assert!(archive.by_name("word/header1.xml").is_ok());
    }

    fn read_entry(archive: &mut ZipArchive<File>, name: &str) -> String {
        let mut value = String::new();
        archive
            .by_name(name)
            .unwrap()
            .read_to_string(&mut value)
            .unwrap();
        value
    }
}
