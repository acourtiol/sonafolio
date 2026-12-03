//! Transcript-only semantic chunking, ranking, and a private per-library vector cache.
//! Cache files contain vectors and hashed content anchors only, never transcript text or paths.

use crate::search::{SearchHit, SearchLine, SearchSession};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const TARGET_CHARS: usize = 700;
const MAX_CHUNK_BYTES: usize = 1_600;
const MAX_SPEAKER_PREFIX_CHARS: usize = 128;
const MIN_SCORE: f32 = 0.55;
const MAX_RELATED_HITS: usize = 5;
const CACHE_MAGIC: &[u8; 4] = b"LSVC";
const CACHE_VERSION: u32 = 1;
const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CACHE_CHUNKS: usize = 100_000;
const MAX_VECTOR_DIMENSIONS: usize = 8192;
const MAX_METHOD_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    /// Inclusive index into the projected `SearchSession::lines` array.
    pub first_line: usize,
    /// Inclusive index into the projected `SearchSession::lines` array.
    pub last_line: usize,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct ScoredHit {
    pub hit: SearchHit,
    pub score: f32,
}

/// Greedily group projected, nonblank transcript lines into bounded context windows.
/// Consecutive windows overlap by one text piece so thoughts at a boundary remain visible.
pub fn chunks(session: &SearchSession) -> Vec<Chunk> {
    let mut pieces = Vec::new();
    for (line_index, line) in session.lines.iter().enumerate() {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let speaker = line.speaker.trim();
        let prefix = if speaker.is_empty() {
            String::new()
        } else {
            speaker_prefix(speaker)
        };
        let text_capacity = TARGET_CHARS - prefix.chars().count();
        let byte_capacity = MAX_CHUNK_BYTES - prefix.len();
        for fragment in split_text(text, text_capacity, byte_capacity) {
            if !fragment.is_empty() {
                pieces.push(TextPiece {
                    line_index,
                    speaker: speaker.to_owned(),
                    text: fragment,
                });
            }
        }
    }
    if pieces.is_empty() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut start = 0;
    while start < pieces.len() {
        let mut text = String::new();
        let mut last_speaker: Option<&str> = None;
        let mut end = start;
        for (index, piece) in pieces.iter().enumerate().skip(start) {
            let prefix =
                if !piece.speaker.is_empty() && last_speaker != Some(piece.speaker.as_str()) {
                    speaker_prefix(&piece.speaker)
                } else {
                    String::new()
                };
            let extra = prefix.chars().count() + piece.text.chars().count() + 1;
            let extra_bytes = prefix.len() + piece.text.len() + 1;
            if !text.is_empty()
                && (text.chars().count() + extra > TARGET_CHARS
                    || text.len() + extra_bytes > MAX_CHUNK_BYTES)
            {
                break;
            }
            text.push_str(&prefix);
            text.push_str(&piece.text);
            text.push('\n');
            last_speaker = Some(&piece.speaker);
            end = index;
        }
        let text = text.trim_end_matches('\n').to_owned();
        if !text.trim().is_empty() {
            result.push(Chunk {
                first_line: pieces[start].line_index,
                last_line: pieces[end].line_index,
                text,
            });
        }
        if end == pieces.len() - 1 {
            break;
        }
        // A single oversized line has multiple pieces with the same line index; advancing by
        // one piece still makes progress while retaining a small fragment overlap.
        start = if end > start { end } else { end + 1 };
    }
    result
}

struct TextPiece {
    line_index: usize,
    speaker: String,
    text: String,
}

fn speaker_prefix(speaker: &str) -> String {
    let mut prefix = speaker
        .chars()
        .take(MAX_SPEAKER_PREFIX_CHARS)
        .collect::<String>();
    if speaker.chars().count() > MAX_SPEAKER_PREFIX_CHARS {
        prefix.push('…');
    }
    prefix.push_str(": ");
    prefix
}

fn split_text(text: &str, max_chars: usize, max_bytes: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (byte_index, ch) in text.char_indices() {
        if count == max_chars || byte_index - start + ch.len_utf8() > max_bytes {
            pieces.push(text[start..byte_index].to_owned());
            start = byte_index;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        pieces.push(text[start..].to_owned());
    }
    pieces
}

/// Rank semantic matches for one session. Exact transcript hits suppress only the same
/// projected `(seq, part, insertion_id)` anchor; OCR and speaker-name hits are separate.
pub fn related(
    query: &[f32],
    session: &SearchSession,
    chunks: &[Chunk],
    vectors: &[Vec<f32>],
    exact_hits: &[SearchHit],
) -> Vec<ScoredHit> {
    let Some(query) = normalize(query) else {
        return Vec::new();
    };
    let exact: HashSet<_> = exact_hits
        .iter()
        .filter(|hit| hit.seq >= 0 && !hit.is_speaker_name_match && hit.slide_id.is_none())
        .map(anchor_from_hit)
        .collect();

    let mut candidates = Vec::new();
    for (chunk, vector) in chunks.iter().zip(vectors) {
        if chunk.first_line > chunk.last_line || chunk.last_line >= session.lines.len() {
            continue;
        }
        if chunk_overlaps_exact(chunk, &session.lines, &exact) {
            continue;
        }
        let Some(vector) = normalize(vector) else {
            continue;
        };
        if vector.len() != query.len() {
            continue;
        }
        let score = dot(&query, &vector);
        if !score.is_finite() || score < MIN_SCORE {
            continue;
        }
        candidates.push((chunk, score));
    }
    candidates.sort_by(|(left, left_score), (right, right_score)| {
        right_score
            .total_cmp(left_score)
            .then_with(|| left.first_line.cmp(&right.first_line))
            .then_with(|| left.last_line.cmp(&right.last_line))
    });

    let mut selected: Vec<&Chunk> = Vec::new();
    let mut hits = Vec::new();
    for (chunk, score) in candidates {
        if selected.iter().any(|other| ranges_overlap(chunk, other)) {
            continue;
        }
        let Some(line) = session.lines.get(chunk.first_line) else {
            continue;
        };
        hits.push(ScoredHit {
            hit: semantic_hit(line, &chunk.text),
            score,
        });
        selected.push(chunk);
        if hits.len() == MAX_RELATED_HITS {
            break;
        }
    }
    hits
}

fn chunk_overlaps_exact(chunk: &Chunk, lines: &[SearchLine], exact: &HashSet<Anchor>) -> bool {
    lines[chunk.first_line..=chunk.last_line]
        .iter()
        .any(|line| exact.contains(&anchor_from_line(line)))
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Anchor {
    seq: i64,
    part_index: u32,
    insertion_id: Option<String>,
}

fn anchor_from_line(line: &SearchLine) -> Anchor {
    Anchor {
        seq: line.seq,
        part_index: line.part_index,
        insertion_id: line.insertion_id.clone(),
    }
}

fn anchor_from_hit(hit: &SearchHit) -> Anchor {
    Anchor {
        seq: hit.seq,
        part_index: hit.part_index,
        insertion_id: hit.insertion_id.clone(),
    }
}

fn ranges_overlap(left: &Chunk, right: &Chunk) -> bool {
    left.first_line <= right.last_line && right.first_line <= left.last_line
}

fn semantic_hit(line: &SearchLine, text: &str) -> SearchHit {
    SearchHit {
        seq: line.seq,
        part_index: line.part_index,
        insertion_id: line.insertion_id.clone(),
        start_ms: line.start_ms,
        speaker: line.speaker.clone(),
        snippet: snippet(text),
        matched_term: String::new(),
        matches_original_only: false,
        is_speaker_name_match: false,
        slide_id: None,
        slide_sha256: None,
    }
}

fn snippet(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let prefix = chars.by_ref().take(160).collect::<String>();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn normalize(vector: &[f32]) -> Option<Vec<f32>> {
    if vector.is_empty() || vector.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let squared_norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>();
    if !squared_norm.is_finite() || squared_norm <= f64::EPSILON {
        return None;
    }
    let inverse_norm = (1.0 / squared_norm.sqrt()) as f32;
    let normalized = vector
        .iter()
        .map(|value| value * inverse_norm)
        .collect::<Vec<_>>();
    normalized
        .iter()
        .all(|value| value.is_finite())
        .then_some(normalized)
}

fn dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum::<f32>()
        .clamp(-1.0, 1.0)
}

/// A library-local, per-session cache for normalized embeddings.
pub struct VectorCache {
    namespace: PathBuf,
    method: String,
    dimensions: usize,
}

impl VectorCache {
    pub fn new(
        cache_root: &Path,
        library_root: &Path,
        method: &str,
        dimensions: usize,
    ) -> io::Result<Self> {
        validate_cache_config(method, dimensions)?;
        let library = library_root.canonicalize()?;
        let namespace = cache_root
            .join("semantic-v1")
            .join(hex(&digest(path_bytes(&library))));
        fs::create_dir_all(&namespace)?;
        Ok(Self {
            // Same-directory publication also uses the extended absolute path on Windows.
            namespace: namespace.canonicalize()?,
            method: method.to_owned(),
            dimensions,
        })
    }

    /// Open an existing library namespace without creating or changing any directories. This is
    /// used by read-only consumers such as MCP, which may reuse an index made by the desktop but
    /// must never initialize or maintain that index themselves.
    pub fn open_read_only(
        cache_root: &Path,
        library_root: &Path,
        method: &str,
        dimensions: usize,
    ) -> io::Result<Self> {
        validate_cache_config(method, dimensions)?;
        let cache_metadata = fs::symlink_metadata(cache_root)?;
        reject_cache_link(&cache_metadata)?;
        if !cache_metadata.is_dir() {
            return Err(invalid("Semantic cache root is not a directory."));
        }
        let cache_root = cache_root.canonicalize()?;
        let library = library_root.canonicalize()?;
        let semantic_root = existing_cache_directory(&cache_root, "semantic-v1")?;
        let name = hex(&digest(path_bytes(&library)));
        let namespace = existing_cache_directory(&semantic_root, &name)?;
        if !namespace.starts_with(&cache_root) {
            return Err(invalid("Semantic cache namespace escapes its root."));
        }
        Ok(Self {
            namespace,
            method: method.to_owned(),
            dimensions,
        })
    }

    pub fn load(&self, session_path: &Path, chunks: &[Chunk]) -> io::Result<Option<Vec<Vec<f32>>>> {
        self.load_with_presence(session_path, chunks)
            .map(|(_, vectors)| vectors)
    }

    /// Like `load`, while indicating whether a regular cache entry exists. The presence bit lets
    /// callers report stale coverage separately from sessions that have never been indexed.
    pub fn load_with_presence(
        &self,
        session_path: &Path,
        chunks: &[Chunk],
    ) -> io::Result<(bool, Option<Vec<Vec<f32>>>)> {
        self.load_with_presence_cancellable(session_path, chunks, None)
    }

    /// Cancellable variant for request workers reading potentially large cache files.
    pub fn load_with_presence_cancellable(
        &self,
        session_path: &Path,
        chunks: &[Chunk],
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<(bool, Option<Vec<Vec<f32>>>)> {
        validate_chunks(chunks)?;
        let path = self.session_file(session_path)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((false, None)),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES {
            return Ok((true, None));
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((false, None)),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        let mut reader = Read::take(file, MAX_CACHE_BYTES + 1);
        let mut buffer = [0; 64 * 1024];
        loop {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "request cancelled",
                ));
            }
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
            if bytes.len() as u64 > MAX_CACHE_BYTES {
                return Ok((true, None));
            }
        }
        decode_cache(&bytes, &self.method, self.dimensions, chunks).map(|vectors| (true, vectors))
    }

    pub fn save(
        &self,
        session_path: &Path,
        chunks: &[Chunk],
        vectors: &[Vec<f32>],
    ) -> io::Result<()> {
        validate_chunks(chunks)?;
        if chunks.len() != vectors.len() {
            return Err(invalid("Semantic cache chunk and vector counts differ."));
        }
        if chunks.len() > MAX_CACHE_CHUNKS {
            return Err(invalid("Semantic cache has too many chunks."));
        }
        let vector_bytes = chunks
            .len()
            .checked_mul(self.dimensions)
            .and_then(|values| values.checked_mul(std::mem::size_of::<f32>()))
            .ok_or_else(|| invalid("Semantic cache size overflow."))?;
        let header_bytes = 4usize
            .checked_add(4 + 4 + self.method.len() + 4 + 4 + 32)
            .ok_or_else(|| invalid("Semantic cache size overflow."))?;
        if vector_bytes
            .checked_add(header_bytes)
            .is_none_or(|total| total as u64 > MAX_CACHE_BYTES)
        {
            return Err(invalid("Semantic cache exceeds the size limit."));
        }
        for vector in vectors {
            if vector.len() != self.dimensions || normalize(vector).is_none() {
                return Err(invalid(
                    "Semantic cache vector has invalid values or dimensions.",
                ));
            }
        }

        let fingerprint = chunks_fingerprint(&self.method, self.dimensions, chunks);
        let mut staged = tempfile::NamedTempFile::new_in(&self.namespace)?;
        staged.write_all(CACHE_MAGIC)?;
        staged.write_all(&CACHE_VERSION.to_le_bytes())?;
        staged.write_all(&(self.method.len() as u32).to_le_bytes())?;
        staged.write_all(self.method.as_bytes())?;
        staged.write_all(&(self.dimensions as u32).to_le_bytes())?;
        staged.write_all(&(chunks.len() as u32).to_le_bytes())?;
        staged.write_all(&fingerprint)?;
        for vector in vectors {
            let normalized = normalize(vector).expect("validated above");
            for value in normalized {
                staged.write_all(&value.to_le_bytes())?;
            }
        }
        staged.as_file().sync_all()?;
        let path = self.session_file(session_path)?;
        // Close the writing handle before another publisher can see the new path.
        publish_cache(staged.into_temp_path(), &path)?;
        sync_directory(&self.namespace);
        Ok(())
    }

    /// Remove only regular `.vec` cache entries in this library namespace that no longer map
    /// to a current session. Other cache files and subdirectories are left untouched.
    pub fn prune(&self, current_paths: &[PathBuf]) -> io::Result<()> {
        let mut current = HashSet::with_capacity(current_paths.len());
        for path in current_paths {
            current.insert(self.cache_filename(path)?);
        }
        for entry in fs::read_dir(&self.namespace)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if path.extension().is_some_and(|extension| extension == "vec")
                && entry.file_type()?.is_file()
                && valid_cache_name(&name.to_string_lossy())
                && !current.contains(&name.to_string_lossy().into_owned())
            {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn session_file(&self, session_path: &Path) -> io::Result<PathBuf> {
        Ok(self.namespace.join(self.cache_filename(session_path)?))
    }

    fn cache_filename(&self, session_path: &Path) -> io::Result<String> {
        let canonical = session_path.canonicalize()?;
        Ok(format!("{}.vec", hex(&digest(path_bytes(&canonical)))))
    }
}

fn validate_cache_config(method: &str, dimensions: usize) -> io::Result<()> {
    if method.is_empty()
        || method.len() > MAX_METHOD_BYTES
        || dimensions == 0
        || dimensions > MAX_VECTOR_DIMENSIONS
    {
        return Err(invalid("Semantic cache method or dimensions are invalid."));
    }
    Ok(())
}

fn existing_cache_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let path = parent.join(name);
    let metadata = fs::symlink_metadata(&path)?;
    reject_cache_link(&metadata)?;
    if !metadata.is_dir() {
        return Err(invalid("A semantic cache component is not a directory."));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(parent) {
        return Err(invalid("A semantic cache component escapes its root."));
    }
    Ok(canonical)
}

fn reject_cache_link(metadata: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    if metadata.file_type().is_symlink() || reparse {
        return Err(invalid("Semantic cache paths cannot be links."));
    }
    Ok(())
}

fn publish_cache(mut staged: tempfile::TempPath, destination: &Path) -> io::Result<()> {
    for delay_ms in [5, 15, 40, 100] {
        match staged.persist(destination) {
            Ok(()) => return Ok(()),
            // An open Windows handle can temporarily prevent replacing the destination.
            Err(error)
                if cfg!(windows) && matches!(error.error.raw_os_error(), Some(5 | 32 | 33)) =>
            {
                staged = error.path;
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            Err(error) => return Err(error.error),
        }
    }
    staged.persist(destination).map_err(|error| error.error)
}

fn validate_chunks(chunks: &[Chunk]) -> io::Result<()> {
    if chunks.len() > MAX_CACHE_CHUNKS
        || chunks.iter().any(|chunk| {
            chunk.first_line > chunk.last_line
                || chunk.text.trim().is_empty()
                || chunk.text.chars().count() > TARGET_CHARS
        })
    {
        return Err(invalid(
            "Semantic cache chunks are invalid or exceed limits.",
        ));
    }
    Ok(())
}

fn decode_cache(
    bytes: &[u8],
    expected_method: &str,
    expected_dimensions: usize,
    chunks: &[Chunk],
) -> io::Result<Option<Vec<Vec<f32>>>> {
    let parsed = (|| -> io::Result<Option<Vec<Vec<f32>>>> {
        let mut input = Cursor::new(bytes);
        let mut magic = [0; 4];
        input.read_exact(&mut magic)?;
        if &magic != CACHE_MAGIC || read_u32(&mut input)? != CACHE_VERSION {
            return Ok(None);
        }
        let method_length = read_u32(&mut input)? as usize;
        if method_length == 0 || method_length > MAX_METHOD_BYTES {
            return Ok(None);
        }
        let mut method = vec![0; method_length];
        input.read_exact(&mut method)?;
        let Ok(method) = std::str::from_utf8(&method) else {
            return Ok(None);
        };
        let dimensions = read_u32(&mut input)? as usize;
        let count = read_u32(&mut input)? as usize;
        if method != expected_method
            || dimensions != expected_dimensions
            || count != chunks.len()
            || count > MAX_CACHE_CHUNKS
        {
            return Ok(None);
        }
        let mut fingerprint = [0; 32];
        input.read_exact(&mut fingerprint)?;
        if fingerprint != chunks_fingerprint(expected_method, expected_dimensions, chunks) {
            return Ok(None);
        }
        let values = count
            .checked_mul(dimensions)
            .and_then(|count| count.checked_mul(std::mem::size_of::<f32>()))
            .ok_or_else(|| invalid("Semantic cache size overflow."))?;
        if values as u64 > MAX_CACHE_BYTES
            || bytes.len().saturating_sub(input.position() as usize) != values
        {
            return Ok(None);
        }
        let mut vectors = Vec::with_capacity(count);
        for _ in 0..count {
            let mut vector = Vec::with_capacity(dimensions);
            for _ in 0..dimensions {
                let mut value = [0; 4];
                input.read_exact(&mut value)?;
                vector.push(f32::from_le_bytes(value));
            }
            let Some(vector) = normalize(&vector) else {
                return Ok(None);
            };
            vectors.push(vector);
        }
        Ok(Some(vectors))
    })();
    match parsed {
        Ok(result) => Ok(result),
        Err(_) => Ok(None),
    }
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn chunks_fingerprint(method: &str, dimensions: usize, chunks: &[Chunk]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash_field(&mut hash, &CACHE_VERSION.to_le_bytes());
    hash_field(&mut hash, method.as_bytes());
    hash_field(&mut hash, &(dimensions as u64).to_le_bytes());
    for chunk in chunks {
        hash_field(&mut hash, &(chunk.first_line as u64).to_le_bytes());
        hash_field(&mut hash, &(chunk.last_line as u64).to_le_bytes());
        hash_field(&mut hash, chunk.text.as_bytes());
    }
    hash.finalize().into()
}

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    path.to_string_lossy().as_bytes().to_vec()
}

fn digest(bytes: Vec<u8>) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(DIGITS[(byte >> 4) as usize] as char);
        result.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    result
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn valid_cache_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".vec") else {
        return false;
    };
    stem.len() == 64
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn line(seq: i64, part_index: u32, insertion_id: Option<&str>, text: &str) -> SearchLine {
        SearchLine {
            seq,
            part_index,
            insertion_id: insertion_id.map(str::to_owned),
            start_ms: Some(seq.max(0) as u64 * 100),
            text: text.to_owned(),
            original_text: None,
            speaker: "Alex".into(),
        }
    }

    fn session(lines: Vec<SearchLine>) -> SearchSession {
        SearchSession {
            session_id: "session".into(),
            title: "Session".into(),
            matter_ids: Vec::new(),
            started_at_utc: None,
            app: String::new(),
            participants: Vec::new(),
            lines,
            slides: Vec::new(),
        }
    }

    fn hit(line: &SearchLine) -> SearchHit {
        SearchHit {
            seq: line.seq,
            part_index: line.part_index,
            insertion_id: line.insertion_id.clone(),
            start_ms: line.start_ms,
            speaker: line.speaker.clone(),
            snippet: line.text.clone(),
            matched_term: "term".into(),
            matches_original_only: false,
            is_speaker_name_match: false,
            slide_id: None,
            slide_sha256: None,
        }
    }

    fn chunk(first_line: usize, last_line: usize, text: &str) -> Chunk {
        Chunk {
            first_line,
            last_line,
            text: text.into(),
        }
    }

    #[test]
    fn oversized_utf8_lines_split_with_stable_line_anchors() {
        let session = session(vec![
            line(1, 0, None, &"📚".repeat(900)),
            line(2, 0, None, "final note"),
        ]);
        let chunks = chunks(&session);
        assert!(chunks.len() >= 2);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.text.chars().count() <= TARGET_CHARS
                    && chunk.text.len() <= MAX_CHUNK_BYTES)
        );
        assert!(
            chunks
                .iter()
                .take(chunks.len() - 1)
                .all(|chunk| chunk.first_line == 0 && chunk.last_line == 0)
        );
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.first_line <= chunk.last_line)
        );
        assert!(chunks.iter().any(|chunk| chunk.last_line == 1));
    }

    #[test]
    fn publishes_vectors_under_long_settings_paths() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("recording");
        std::fs::create_dir(&directory).unwrap();
        let private = root
            .path()
            .join("long".repeat(24))
            .join("profile".repeat(14));
        let session = session(vec![line(1, 0, None, "A shipping discussion")]);
        let chunks = chunks(&session);
        let cache = VectorCache::new(&private, root.path(), "test", 2).unwrap();
        cache.save(&directory, &chunks, &[vec![1.0, 0.0]]).unwrap();
        assert_eq!(
            cache.load(&directory, &chunks).unwrap(),
            Some(vec![vec![1.0, 0.0]])
        );
    }

    #[test]
    fn adjacent_multi_line_chunks_retain_one_line_overlap() {
        let session = session(vec![
            line(1, 0, None, &"a".repeat(300)),
            line(2, 0, None, &"b".repeat(300)),
            line(3, 0, None, &"c".repeat(300)),
        ]);
        let chunks = chunks(&session);
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].first_line, chunks[0].last_line), (0, 1));
        assert_eq!((chunks[1].first_line, chunks[1].last_line), (1, 2));
    }

    #[test]
    fn chunks_include_speaker_and_skip_blank_lines() {
        let session = session(vec![line(1, 0, None, "   "), line(2, 0, None, "hello")]);
        let chunks = chunks(&session);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].first_line, 1);
        assert!(chunks[0].text.starts_with("Alex: hello"));
    }

    #[test]
    fn related_normalizes_vectors_ranks_suppresses_exact_anchor_and_dedups_overlap() {
        let session = session(vec![
            line(10, 0, None, "exact match passage"),
            line(11, 0, None, "semantic overlap passage"),
            line(12, 0, None, "different passage"),
            line(13, 0, Some("human-a"), "inserted suggestion"),
        ]);
        let chunks = vec![
            chunk(0, 1, "exact match passage semantic overlap"),
            chunk(1, 2, "semantic overlap passage"),
            chunk(2, 2, "different passage"),
            chunk(3, 3, "inserted suggestion"),
        ];
        let vectors = vec![
            vec![2.0, 0.0],
            vec![1.0, 0.0],
            vec![0.9, 0.1],
            vec![0.9, 0.1],
        ];
        let exact = vec![hit(&session.lines[0])];
        let hits = related(&[1.0, 0.0], &session, &chunks, &vectors, &exact);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].hit.seq, 11);
        assert!(hits[0].score >= hits[1].score);
        assert_eq!(hits[1].hit.seq, 13);
    }

    #[test]
    fn exact_suppression_uses_part_and_insertion_identity_not_slide_or_speaker() {
        let session = session(vec![
            line(5, 0, Some("edit-a"), "suggestion"),
            line(5, 1, Some("edit-b"), "other part"),
        ]);
        let chunks = vec![chunk(0, 0, "suggestion"), chunk(1, 1, "other part")];
        let mut wrong_anchor = hit(&session.lines[0]);
        wrong_anchor.insertion_id = Some("edit-other".into());
        wrong_anchor.part_index = 1;
        let mut speaker_hit = hit(&session.lines[0]);
        speaker_hit.is_speaker_name_match = true;
        let mut ocr_hit = hit(&session.lines[1]);
        ocr_hit.slide_id = Some("slide".into());
        let hits = related(
            &[1.0, 0.0],
            &session,
            &chunks,
            &[vec![1.0, 0.0], vec![1.0, 0.0]],
            &[wrong_anchor, speaker_hit, ocr_hit],
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].hit.insertion_id.as_deref(), Some("edit-a"));
    }

    #[test]
    fn related_skips_nonfinite_vectors_and_caps_ranked_hits_per_session() {
        let session = session((0..8).map(|seq| line(seq, 0, None, "passage")).collect());
        let chunks: Vec<_> = (0..8).map(|index| chunk(index, index, "passage")).collect();
        let vectors = (0..8)
            .map(|index| {
                if index == 0 {
                    vec![f32::NAN, 1.0]
                } else {
                    vec![1.0, 0.0]
                }
            })
            .collect::<Vec<_>>();
        let hits = related(&[1.0, 0.0], &session, &chunks, &vectors, &[]);
        assert_eq!(hits.len(), MAX_RELATED_HITS);
        assert!(hits.iter().all(|hit| hit.score.is_finite()));
        assert_eq!(hits[0].hit.seq, 1);
        assert!(related(&[f32::INFINITY, 0.0], &session, &chunks, &vectors, &[]).is_empty());
    }

    #[test]
    fn vector_cache_round_trips_and_invalidates_method_dimensions_and_text() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        let cache_root = directory.path().join("cache");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("session.json");
        fs::write(&session_path, b"session fixture").unwrap();
        let cache = VectorCache::new(&cache_root, &library, "embed-model@v1", 2).unwrap();
        let chunks = vec![chunk(0, 0, "private transcript text")];
        cache
            .save(&session_path, &chunks, &[vec![2.0, 0.0]])
            .unwrap();
        let loaded = cache.load(&session_path, &chunks).unwrap().unwrap();
        assert_eq!(loaded.len(), 1);
        assert!((loaded[0][0] - 1.0).abs() < 1e-6);
        assert!(
            cache
                .load(&session_path, &[chunk(0, 0, "changed transcript")])
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .load(&session_path, &[chunk(1, 1, "private transcript text")])
                .unwrap()
                .is_none()
        );
        let other_method = VectorCache::new(&cache_root, &library, "embed-model@v2", 2).unwrap();
        assert!(other_method.load(&session_path, &chunks).unwrap().is_none());
        let other_dimensions =
            VectorCache::new(&cache_root, &library, "embed-model@v1", 3).unwrap();
        assert!(
            other_dimensions
                .load(&session_path, &chunks)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn read_only_cache_reports_presence_without_creating_or_modifying_index() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        let cache_root = directory.path().join("cache");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("session.json");
        fs::write(&session_path, b"session fixture").unwrap();
        let chunks = vec![chunk(0, 0, "private transcript text")];

        assert!(VectorCache::open_read_only(&cache_root, &library, "method", 2).is_err());
        assert!(
            !cache_root.exists(),
            "read-only open must not create cache dirs"
        );

        let writable = VectorCache::new(&cache_root, &library, "method-v1", 2).unwrap();
        writable
            .save(&session_path, &chunks, &[vec![1.0, 0.0]])
            .unwrap();
        let read_only = VectorCache::open_read_only(&cache_root, &library, "method-v2", 2).unwrap();
        let (present, vectors) = read_only
            .load_with_presence(&session_path, &chunks)
            .unwrap();
        assert!(present);
        assert!(vectors.is_none(), "a different method is present but stale");

        let same_method =
            VectorCache::open_read_only(&cache_root, &library, "method-v1", 2).unwrap();
        let (present, vectors) = same_method
            .load_with_presence(&session_path, &chunks)
            .unwrap();
        assert!(present);
        assert!(vectors.is_some());
        let cancelled = AtomicBool::new(true);
        let error = same_method
            .load_with_presence_cancellable(&session_path, &chunks, Some(&cancelled))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn corrupt_cache_is_a_miss_and_prune_only_removes_orphan_vecs() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        let cache_root = directory.path().join("cache");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("one.json");
        let orphan_path = library.join("orphan.json");
        fs::write(&session_path, b"1").unwrap();
        fs::write(&orphan_path, b"2").unwrap();
        let cache = VectorCache::new(&cache_root, &library, "method", 2).unwrap();
        let chunks = vec![chunk(0, 0, "text")];
        cache
            .save(&session_path, &chunks, &[vec![1.0, 0.0]])
            .unwrap();
        let orphan_file = cache.session_file(&orphan_path).unwrap();
        fs::write(&orphan_file, b"stale").unwrap();
        let unrelated = cache.namespace.join("keep.txt");
        fs::write(&unrelated, b"unrelated").unwrap();
        fs::write(cache.session_file(&session_path).unwrap(), b"truncated").unwrap();
        assert!(cache.load(&session_path, &chunks).unwrap().is_none());
        cache.prune(std::slice::from_ref(&session_path)).unwrap();
        assert!(!orphan_file.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn library_namespaces_and_cache_files_do_not_persist_paths_or_text() {
        let directory = tempfile::tempdir().unwrap();
        let one = directory.path().join("library one");
        let two = directory.path().join("library two");
        fs::create_dir_all(&one).unwrap();
        fs::create_dir_all(&two).unwrap();
        let session_path = one.join("session.json");
        fs::write(&session_path, b"fixture").unwrap();
        let root = directory.path().join("cache");
        let cache_one = VectorCache::new(&root, &one, "method", 2).unwrap();
        let cache_two = VectorCache::new(&root, &two, "method", 2).unwrap();
        assert_ne!(cache_one.namespace, cache_two.namespace);
        let text = "secret transcript words";
        cache_one
            .save(&session_path, &[chunk(0, 0, text)], &[vec![1.0, 0.0]])
            .unwrap();
        let bytes = fs::read(cache_one.session_file(&session_path).unwrap()).unwrap();
        assert!(
            !bytes
                .windows(text.len())
                .any(|window| window == text.as_bytes())
        );
        assert!(
            !bytes
                .windows(session_path.to_string_lossy().len())
                .any(|window| window == session_path.to_string_lossy().as_bytes())
        );
    }

    #[test]
    fn concurrent_cache_publications_leave_one_complete_version() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        fs::create_dir_all(&library).unwrap();
        let session_path = library.join("session.json");
        fs::write(&session_path, b"session").unwrap();
        let cache = Arc::new(
            VectorCache::new(&directory.path().join("cache"), &library, "method", 2).unwrap(),
        );
        let gate = Arc::new(Barrier::new(2));
        let writers: Vec<_> = [
            (chunk(0, 0, "first text"), vec![1.0, 0.0]),
            (chunk(1, 1, "second text"), vec![0.0, 1.0]),
        ]
        .into_iter()
        .map(|(chunk, vector)| {
            let cache = Arc::clone(&cache);
            let gate = Arc::clone(&gate);
            let session_path = session_path.clone();
            thread::spawn(move || {
                gate.wait();
                cache.save(&session_path, &[chunk], &[vector]).unwrap();
            })
        })
        .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let first = cache
            .load(&session_path, &[chunk(0, 0, "first text")])
            .unwrap();
        let second = cache
            .load(&session_path, &[chunk(1, 1, "second text")])
            .unwrap();
        assert!(first.is_some() ^ second.is_some());
    }
}
