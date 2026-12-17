//! Bounded text extraction for documents attached to a notebook.
//!
//! The result retains the original bytes and source identity alongside extracted
//! page text, so callers can store the source and cite the page that supplied text.
mod office;
use lopdf::Document;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::Builder;
use uuid::Uuid;

const MAX_SOURCE_BYTES: usize = 25 * 1024 * 1024;
const MAX_PDF_PAGES: usize = 250;
const MAX_PAGE_CONTENT_BYTES: usize = 1024 * 1024;
const MAX_EXTRACTED_TEXT_BYTES: usize = 5 * 1024 * 1024;
const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DOCUMENTS: usize = 1_000;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_QUERY_BYTES: usize = 512;
const SEARCH_SNIPPET_CHARS: usize = 260;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DocumentFormat {
    Pdf,
    PlainText,
    Markdown,
    Word,
    PowerPoint,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPage {
    /// One-based page number. Plain text and Markdown use page 1.
    pub page_number: u32,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedDocument {
    pub source_name: String,
    pub format: DocumentFormat,
    /// SHA-256 of `source_bytes`, suitable for verifying the preserved source.
    pub sha256: String,
    /// The exact input bytes, retained so a caller can store the original document.
    pub source_bytes: Vec<u8>,
    /// Extracted text in source order. PDF page numbers remain available for citations.
    pub pages: Vec<DocumentPage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDocument {
    pub id: String,
    pub title: String,
    pub source_name: String,
    pub collection: Option<String>,
    pub page_count: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentMatch {
    pub document_id: String,
    pub title: String,
    pub source_name: String,
    pub collection: Option<String>,
    pub page_number: u32,
    /// A short excerpt. Use `read_document_page` for the complete page text.
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentManifest {
    schema_version: u32,
    id: String,
    title: String,
    source_name: String,
    format: DocumentFormat,
    sha256: String,
    source_size_bytes: usize,
    pages_sha256: String,
    page_count: usize,
    collection: Option<String>,
}

/// Extract PDF, UTF-8 text, or Markdown while retaining the original source bytes.
///
/// PDFs are limited to 250 pages, 1 MiB of decompressed page content per page, and
/// 5 MiB of total extracted text. The source itself is limited to 25 MiB.
pub fn extract_document(source_name: &str, source_bytes: Vec<u8>) -> io::Result<ExtractedDocument> {
    if source_bytes.len() > MAX_SOURCE_BYTES {
        return Err(invalid("The document exceeds the 25 MB import limit."));
    }
    let source_name = source_name
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("document");
    let extension = source_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let (format, pages) = match extension.as_str() {
        "docx" => (DocumentFormat::Word, office::extract(&source_bytes, false)?),
        "pptx" => (
            DocumentFormat::PowerPoint,
            office::extract(&source_bytes, true)?,
        ),
        "pdf" => (DocumentFormat::Pdf, extract_pdf(&source_bytes)?),
        "txt" | "text" => (DocumentFormat::PlainText, extract_utf8(&source_bytes)?),
        "md" | "markdown" => (DocumentFormat::Markdown, extract_utf8(&source_bytes)?),
        _ => {
            return Err(invalid(
                "Use a PDF, DOCX, PPTX, text, or Markdown document.",
            ));
        }
    };
    let sha256 = hex::encode(Sha256::digest(&source_bytes));
    Ok(ExtractedDocument {
        source_name: source_name.to_owned(),
        format,
        sha256,
        source_bytes,
        pages,
    })
}

fn extract_utf8(source_bytes: &[u8]) -> io::Result<Vec<DocumentPage>> {
    let text = std::str::from_utf8(source_bytes)
        .map_err(|_| invalid("The document is not valid UTF-8."))?;
    if text.trim().is_empty() {
        return Err(invalid("The document contains no text."));
    }
    Ok(vec![DocumentPage {
        page_number: 1,
        text: text.to_owned(),
    }])
}

fn extract_pdf(source_bytes: &[u8]) -> io::Result<Vec<DocumentPage>> {
    let document = Document::load_mem(source_bytes)
        .map_err(|error| invalid(format!("The PDF could not be opened: {error}")))?;
    let page_numbers = document.get_pages().into_keys().collect::<Vec<_>>();
    if page_numbers.is_empty() {
        return Err(invalid("The PDF has no pages."));
    }
    if page_numbers.len() > MAX_PDF_PAGES {
        return Err(invalid("The PDF contains more than 250 pages."));
    }

    let mut total_text_bytes = 0usize;
    let mut pages = Vec::with_capacity(page_numbers.len());
    for page_number in page_numbers {
        let chunks =
            document.extract_text_chunks_with_limit(&[page_number], MAX_PAGE_CONTENT_BYTES);
        let mut text = String::new();
        for chunk in chunks {
            let chunk = chunk.map_err(|error| {
                invalid(format!(
                    "Could not extract text from PDF page {page_number}: {error}"
                ))
            })?;
            total_text_bytes = total_text_bytes.saturating_add(chunk.len());
            if total_text_bytes > MAX_EXTRACTED_TEXT_BYTES {
                return Err(invalid("The extracted PDF text exceeds the 5 MB limit."));
            }
            text.push_str(&chunk);
        }
        pages.push(DocumentPage { page_number, text });
    }
    if pages.iter().all(|page| page.text.trim().is_empty()) {
        return Err(invalid("The PDF contains no extractable text."));
    }
    Ok(pages)
}

/// Store one local document and its extracted, page-addressable text.
///
/// The original is copied unchanged into the library. Re-importing the same bytes
/// into the same collection returns the existing document. Imports are published
/// by atomically renaming a fully written staging directory.
pub fn import_document(
    root: &Path,
    path: &Path,
    collection: Option<&str>,
) -> io::Result<StoredDocument> {
    validate_collection(collection)?;
    let path_metadata = fs::symlink_metadata(path)?;
    if !path_metadata.file_type().is_file() {
        return Err(invalid("Choose a regular document file."));
    }
    if path_metadata.len() > MAX_SOURCE_BYTES as u64 {
        return Err(invalid("The document exceeds the 25 MB import limit."));
    }
    let mut source = Vec::new();
    File::open(path)?
        .take((MAX_SOURCE_BYTES + 1) as u64)
        .read_to_end(&mut source)?;
    if source.len() > MAX_SOURCE_BYTES {
        return Err(invalid("The document exceeds the 25 MB import limit."));
    }
    let source_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document");
    let extracted = extract_document(source_name, source)?;
    let title = title_from_source(&extracted.source_name);
    let collection = collection.map(str::to_owned);
    let documents = documents_directory(root, true)?
        .ok_or_else(|| invalid("The library documents folder could not be created."))?;
    let _guard = crate::lock_session(&documents)?;

    for existing in list_document_directories(&documents)? {
        let manifest = read_document_manifest(&existing)?;
        if manifest.sha256 == extracted.sha256 && manifest.collection == collection {
            let source_path = existing.join("source.bin");
            let existing_source = read_regular_file(&source_path, MAX_SOURCE_BYTES)?;
            if hex::encode(Sha256::digest(&existing_source)) != manifest.sha256 {
                return Err(invalid(
                    "A stored document failed its source integrity check.",
                ));
            }
            read_document_pages(&existing, &manifest)?;
            return Ok(stored_document(manifest));
        }
    }

    if list_document_directories(&documents)?.len() >= MAX_DOCUMENTS {
        return Err(invalid("This library already contains 1,000 documents."));
    }
    let id = Uuid::new_v4().simple().to_string();
    let stage = Builder::new()
        .prefix(".document-import-")
        .tempdir_in(&documents)?;
    write_new(&stage.path().join("source.bin"), &extracted.source_bytes)?;
    let pages = serde_json::to_vec(&extracted.pages).map_err(io::Error::other)?;
    if pages.len() > MAX_INDEX_BYTES {
        return Err(invalid(
            "The extracted page index exceeds its storage limit.",
        ));
    }
    write_new(&stage.path().join("pages.json"), &pages)?;
    let manifest = DocumentManifest {
        schema_version: 1,
        id: id.clone(),
        title,
        source_name: extracted.source_name,
        format: extracted.format,
        sha256: extracted.sha256,
        source_size_bytes: extracted.source_bytes.len(),
        pages_sha256: hex::encode(Sha256::digest(&pages)),
        page_count: extracted.pages.len(),
        collection,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    write_new(&stage.path().join("provenance.json"), &manifest_bytes)?;
    let destination = documents.join(&id);
    crate::rename_noclobber(stage.path(), &destination)?;
    Ok(stored_document(manifest))
}

/// Return bounded page excerpts that contain every query term.
///
/// `Some(collection)` restricts search to that exact collection. `None` searches
/// all collections. Each result names the source page for an in-app citation.
pub fn search_documents(
    root: &Path,
    query: &str,
    collection: Option<&str>,
) -> io::Result<Vec<DocumentMatch>> {
    validate_collection(collection)?;
    if query.len() > MAX_QUERY_BYTES {
        return Err(invalid("The document search query is too long."));
    }
    let terms = query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let Some(documents) = documents_directory(root, false)? else {
        return Ok(Vec::new());
    };
    let entries = list_document_directories(&documents)?;
    let mut scanned_index_bytes = 0usize;
    let mut matches = Vec::new();
    'documents: for directory in entries {
        let manifest = read_document_manifest(&directory)?;
        if collection.is_some_and(|scope| manifest.collection.as_deref() != Some(scope)) {
            continue;
        }
        let pages_bytes = read_regular_file(&directory.join("pages.json"), MAX_INDEX_BYTES)?;
        scanned_index_bytes = scanned_index_bytes.saturating_add(pages_bytes.len());
        if scanned_index_bytes > 100 * 1024 * 1024 {
            return Err(invalid(
                "Document search is limited to 100 MB of indexed text per query.",
            ));
        }
        if hex::encode(Sha256::digest(&pages_bytes)) != manifest.pages_sha256 {
            return Err(invalid("A document page index failed its integrity check."));
        }
        let pages: Vec<DocumentPage> =
            serde_json::from_slice(&pages_bytes).map_err(io::Error::other)?;
        validate_pages(&manifest, &pages)?;
        for page in pages {
            let folded = page.text.to_lowercase();
            if terms.iter().all(|term| folded.contains(term)) {
                matches.push(DocumentMatch {
                    document_id: manifest.id.clone(),
                    title: manifest.title.clone(),
                    source_name: manifest.source_name.clone(),
                    collection: manifest.collection.clone(),
                    page_number: page.page_number,
                    text: excerpt(&page.text, &terms),
                });
                if matches.len() >= MAX_SEARCH_RESULTS {
                    break 'documents;
                }
            }
        }
    }
    matches.sort_by(|left, right| {
        left.title
            .cmp(&right.title)
            .then_with(|| left.source_name.cmp(&right.source_name))
            .then_with(|| left.page_number.cmp(&right.page_number))
    });
    Ok(matches)
}

/// Read a complete page by document ID and one-based page number.
pub fn read_document_page(root: &Path, id: &str, page: u32) -> io::Result<String> {
    if !portable_id(id) || page == 0 {
        return Err(invalid("Choose a valid document ID and page number."));
    }
    let documents = documents_directory(root, false)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The document was not found."))?;
    let directory = crate::trash::owned_directory(&documents, &documents.join(id))?;
    reject_document_symlinks(&directory)?;
    let manifest = read_document_manifest(&directory)?;
    if manifest.id != id {
        return Err(invalid("The document ID does not match its stored folder."));
    }
    let source = read_regular_file(&directory.join("source.bin"), MAX_SOURCE_BYTES)?;
    if source.len() != manifest.source_size_bytes
        || hex::encode(Sha256::digest(&source)) != manifest.sha256
    {
        return Err(invalid(
            "The stored document failed its source integrity check.",
        ));
    }
    let pages = read_document_pages(&directory, &manifest)?;
    pages
        .into_iter()
        .find(|candidate| candidate.page_number == page)
        .map(|candidate| candidate.text)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The document page was not found."))
}

fn validate_collection(collection: Option<&str>) -> io::Result<()> {
    if collection.is_some_and(|value| !portable_id(value) || value.len() > 128) {
        return Err(invalid("Choose a valid collection ID."));
    }
    Ok(())
}

fn prepare_document_library(root: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.file_type().is_dir() {
        return Err(invalid("Choose a local recordings library."));
    }
    let root = root.canonicalize()?;
    if path_exists(&root.join("library-id"))? || path_exists(&root.join("session.json"))? {
        return Err(invalid(
            "Choose a recordings library folder, not a notebook.",
        ));
    }
    Ok(root)
}

fn documents_directory(root: &Path, create: bool) -> io::Result<Option<PathBuf>> {
    let root = prepare_document_library(root)?;
    let path = root.join("documents");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            Ok(Some(crate::trash::owned_directory(&root, &path)?))
        }
        Ok(_) => Err(invalid(
            "The library documents path is not a real directory.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => match fs::create_dir(&path) {
            Ok(()) => Ok(Some(crate::trash::owned_directory(&root, &path)?)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Ok(Some(crate::trash::owned_directory(&root, &path)?))
            }
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    }
}

fn list_document_directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(invalid(
                "The library documents folder contains a symbolic link.",
            ));
        }
        if metadata.file_type().is_file() {
            if entry.file_name() == ".sonafolio-session.lock" {
                continue;
            }
            return Err(invalid(
                "The library documents folder contains an unexpected file.",
            ));
        }
        if !metadata.file_type().is_dir() {
            return Err(invalid(
                "The library documents folder contains an unsupported entry.",
            ));
        }
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.starts_with(".document-import-"))
        {
            continue;
        }
        if name.to_str().filter(|name| portable_id(name)).is_none() {
            return Err(invalid(
                "The library documents folder contains an invalid document ID.",
            ));
        }
        let directory = crate::trash::owned_directory(root, &path)?;
        reject_document_symlinks(&directory)?;
        directories.push(directory);
        if directories.len() > MAX_DOCUMENTS {
            return Err(invalid("This library contains more than 1,000 documents."));
        }
    }
    directories.sort();
    Ok(directories)
}

fn reject_document_symlinks(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(invalid("The stored document contains a symbolic link."));
        }
        if metadata.file_type().is_dir() {
            return Err(invalid(
                "The stored document has an unsupported subdirectory.",
            ));
        }
        if !metadata.file_type().is_file() {
            return Err(invalid(
                "The stored document contains an unsupported entry.",
            ));
        }
    }
    Ok(())
}

fn read_document_manifest(directory: &Path) -> io::Result<DocumentManifest> {
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| portable_id(name))
        .ok_or_else(|| invalid("The stored document ID is invalid."))?;
    let bytes = read_regular_file(&directory.join("provenance.json"), 64 * 1024)?;
    let manifest: DocumentManifest = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if manifest.schema_version != 1
        || manifest.id != name
        || !portable_id(&manifest.id)
        || !valid_source_name(&manifest.source_name)
        || manifest.title.len() > 720
        || manifest.title.chars().any(char::is_control)
        || manifest.source_size_bytes > MAX_SOURCE_BYTES
        || manifest.page_count == 0
        || manifest.page_count > MAX_PDF_PAGES
        || manifest.sha256.len() != 64
        || !manifest.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || manifest.pages_sha256.len() != 64
        || !manifest
            .pages_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid("The stored document provenance is invalid."));
    }
    validate_collection(manifest.collection.as_deref())?;
    let source = fs::symlink_metadata(directory.join("source.bin"))?;
    if !source.file_type().is_file() || source.len() != manifest.source_size_bytes as u64 {
        return Err(invalid(
            "The stored document source is missing or has changed.",
        ));
    }
    Ok(manifest)
}

fn read_document_pages(
    directory: &Path,
    manifest: &DocumentManifest,
) -> io::Result<Vec<DocumentPage>> {
    let pages_bytes = read_regular_file(&directory.join("pages.json"), MAX_INDEX_BYTES)?;
    if hex::encode(Sha256::digest(&pages_bytes)) != manifest.pages_sha256 {
        return Err(invalid(
            "The document page index failed its integrity check.",
        ));
    }
    let pages: Vec<DocumentPage> =
        serde_json::from_slice(&pages_bytes).map_err(io::Error::other)?;
    validate_pages(manifest, &pages)?;
    Ok(pages)
}

fn validate_pages(manifest: &DocumentManifest, pages: &[DocumentPage]) -> io::Result<()> {
    if pages.len() != manifest.page_count || pages.len() > MAX_PDF_PAGES {
        return Err(invalid("The stored document page count is invalid."));
    }
    let mut previous = 0;
    let mut total_text_bytes = 0usize;
    let mut seen = HashSet::new();
    for page in pages {
        if page.page_number == 0 || !seen.insert(page.page_number) || page.page_number <= previous {
            return Err(invalid("The stored document page numbers are invalid."));
        }
        previous = page.page_number;
        total_text_bytes = total_text_bytes.saturating_add(page.text.len());
        if total_text_bytes > MAX_EXTRACTED_TEXT_BYTES {
            return Err(invalid("The stored document text exceeds its size limit."));
        }
    }
    Ok(())
}

fn read_regular_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() || metadata.len() > limit as u64 {
        return Err(invalid(
            "A stored document file is not regular or exceeds its size limit.",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid("A stored document file exceeds its size limit."));
    }
    Ok(bytes)
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn stored_document(manifest: DocumentManifest) -> StoredDocument {
    StoredDocument {
        id: manifest.id,
        title: manifest.title,
        source_name: manifest.source_name,
        collection: manifest.collection,
        page_count: manifest.page_count,
        sha256: manifest.sha256,
    }
}

fn title_from_source(source_name: &str) -> String {
    let title = Path::new(source_name)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(source_name)
        .chars()
        .filter(|character| !character.is_control())
        .take(180)
        .collect::<String>()
        .trim()
        .to_owned();
    if title.is_empty() {
        "Imported document".to_owned()
    } else {
        title
    }
}

fn excerpt(text: &str, terms: &[String]) -> String {
    let folded = text.to_lowercase();
    let position = terms
        .first()
        .and_then(|term| folded.find(term))
        .unwrap_or_default()
        .min(text.len());
    let character_position = text
        .char_indices()
        .take_while(|(offset, _)| *offset < position)
        .count();
    let start = character_position.saturating_sub(SEARCH_SNIPPET_CHARS / 3);
    let mut excerpt = text
        .chars()
        .skip(start)
        .take(SEARCH_SNIPPET_CHARS)
        .collect::<String>();
    if text.chars().count() > start + SEARCH_SNIPPET_CHARS {
        excerpt.push('…');
    }
    excerpt
}

fn portable_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_source_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.contains(['/', '\\'])
        && !value.chars().any(char::is_control)
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::{
        DocumentFormat, extract_document, import_document, read_document_page, search_documents,
    };
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };

    fn pdf_with_pages(text_by_page: &[&str]) -> Vec<u8> {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Courier",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_ids = text_by_page
            .iter()
            .map(|text| {
                let operations = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![
                        Operation::new("BT", vec![]),
                        Operation::new("Tf", vec!["F1".into(), 12.into()]),
                        Operation::new("Td", vec![100.into(), 700.into()]),
                        Operation::new("Tj", vec![Object::string_literal(*text)]),
                        Operation::new("ET", vec![]),
                    ]
                };
                let content = Content { operations }.encode().unwrap();
                let content_id = document.add_object(Stream::new(dictionary! {}, content));
                document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "Contents" => content_id,
                })
            })
            .collect::<Vec<_>>();
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => page_ids.len() as i64,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pdf_extraction_keeps_page_numbers_and_source_provenance() {
        let bytes = pdf_with_pages(&["First page", "Second page"]);
        let result = extract_document("/private/path/brief.pdf", bytes.clone()).unwrap();
        assert_eq!(result.format, DocumentFormat::Pdf);
        assert_eq!(result.source_name, "brief.pdf");
        assert_eq!(result.source_bytes, bytes);
        assert_eq!(result.pages.len(), 2);
        assert_eq!(result.pages[0].page_number, 1);
        assert!(result.pages[0].text.contains("First page"));
        assert_eq!(result.pages[1].page_number, 2);
        assert!(result.pages[1].text.contains("Second page"));
        assert_eq!(result.sha256.len(), 64);
    }

    #[test]
    fn corrupt_pdf_is_rejected() {
        assert!(extract_document("broken.pdf", b"not a PDF".to_vec()).is_err());
    }

    #[test]
    fn valid_pdf_without_text_is_rejected() {
        let bytes = pdf_with_pages(&[""]);
        let error = extract_document("empty.pdf", bytes).unwrap_err();
        assert!(error.to_string().contains("no extractable text"));
    }

    #[test]
    fn markdown_extraction_preserves_source_text_and_identity() {
        let source = b"# Meeting brief\n\nReview the proposal.".to_vec();
        let result = extract_document("brief.md", source.clone()).unwrap();
        assert_eq!(result.format, DocumentFormat::Markdown);
        assert_eq!(result.source_bytes, source);
        assert_eq!(result.pages[0].page_number, 1);
        assert!(result.pages[0].text.contains("Review the proposal."));
    }

    #[test]
    fn document_store_deduplicates_by_collection_and_searches_cited_pages() {
        let temporary = tempfile::tempdir().unwrap();
        let library = temporary.path().join("library");
        std::fs::create_dir(&library).unwrap();
        let source = temporary.path().join("Project Notes.md");
        std::fs::write(&source, "The renewal window opens on Thursday.").unwrap();

        let first = import_document(&library, &source, Some("matter-1")).unwrap();
        let duplicate = import_document(&library, &source, Some("matter-1")).unwrap();
        let other_collection = import_document(&library, &source, Some("matter-2")).unwrap();
        assert_eq!(first.id, duplicate.id);
        assert_ne!(first.id, other_collection.id);
        assert_eq!(first.title, "Project Notes");
        assert_eq!(first.source_name, "Project Notes.md");

        let scoped = search_documents(&library, "renewal Thursday", Some("matter-1")).unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].document_id, first.id);
        assert_eq!(scoped[0].page_number, 1);
        assert!(scoped[0].text.contains("renewal window"));
        assert_eq!(
            read_document_page(&library, &first.id, 1).unwrap(),
            "The renewal window opens on Thursday."
        );
        assert_eq!(
            search_documents(&library, "renewal", Some("missing"))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            search_documents(&library, "renewal", None).unwrap().len(),
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn document_page_reader_rejects_symlinked_index_files() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let library = temporary.path().join("library");
        std::fs::create_dir(&library).unwrap();
        let source = temporary.path().join("brief.txt");
        std::fs::write(&source, "Local document text.").unwrap();
        let stored = import_document(&library, &source, None).unwrap();
        let index = library
            .join("documents")
            .join(&stored.id)
            .join("pages.json");
        let outside = temporary.path().join("outside.json");
        std::fs::rename(&index, &outside).unwrap();
        symlink(&outside, &index).unwrap();
        assert!(read_document_page(&library, &stored.id, 1).is_err());
    }
}
