//! Reusable local inference results. Content fingerprints always belong to a library session.
use super::LibraryIndex;
use rusqlite::{OptionalExtension, params};
use std::{collections::HashMap, io};

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS working_notes (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        version TEXT NOT NULL, recipe TEXT NOT NULL, input_hash TEXT NOT NULL, body TEXT NOT NULL,
        PRIMARY KEY(session_id, version, recipe, input_hash)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS passage_vectors (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        version TEXT NOT NULL, recipe TEXT NOT NULL, dimensions INTEGER NOT NULL,
        input_hash TEXT NOT NULL, vector BLOB NOT NULL,
        PRIMARY KEY(session_id, version, recipe, dimensions, input_hash)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS passage_vectors_256 (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        version TEXT NOT NULL, recipe TEXT NOT NULL, dimensions INTEGER NOT NULL CHECK(dimensions=256),
        input_hash TEXT NOT NULL, vector BLOB NOT NULL,
        UNIQUE(session_id, version, recipe, dimensions, input_hash)
    );
    CREATE TABLE IF NOT EXISTS vector_manifests (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        version TEXT NOT NULL, recipe TEXT NOT NULL, dimensions INTEGER NOT NULL,
        source_stamp TEXT NOT NULL, origins TEXT NOT NULL,
        PRIMARY KEY(session_id, version, recipe, dimensions)
    ) WITHOUT ROWID;
";

#[derive(Clone, Copy)]
pub struct DerivedKey<'a> {
    pub session_id: &'a str,
    pub version: &'a str,
    /// Fingerprint of the model, prompt, context, language and preprocessing used by the caller.
    pub recipe: &'a str,
}

#[derive(Clone, Copy)]
pub struct EmbeddingKey<'a> {
    pub scope: DerivedKey<'a>,
    pub dimensions: usize,
}

impl LibraryIndex {
    /// A manifest maps embedded windows to ordinals in the passage projection at one exact stamp.
    pub fn vector_manifest(
        &self,
        key: EmbeddingKey<'_>,
        stamp: &str,
    ) -> io::Result<Option<String>> {
        self.connection().query_row(
            "SELECT origins FROM vector_manifests WHERE session_id=?1 AND version=?2 AND recipe=?3 AND dimensions=?4 AND source_stamp=?5",
            params![key.scope.session_id,key.scope.version,key.scope.recipe,key.dimensions as i64,stamp], |r| r.get(0),
        ).optional().map_err(io::Error::other)
    }

    /// Publish only once every batch succeeded, and only if the projection is still current.
    pub fn save_vector_manifest(
        &self,
        key: EmbeddingKey<'_>,
        stamp: &str,
        origins: &str,
    ) -> io::Result<()> {
        self.connection().execute(
            "INSERT OR REPLACE INTO vector_manifests SELECT id,?2,?3,?4,?5,?6 FROM sessions WHERE id=?1 AND active_version=?2 AND source_stamp=?5",
            params![key.scope.session_id,key.scope.version,key.scope.recipe,key.dimensions as i64,stamp,origins],
        ).map(|_| ()).map_err(io::Error::other)
    }
    pub fn working_notes(&self, key: DerivedKey<'_>) -> io::Result<HashMap<String, String>> {
        let mut stmt = self.connection().prepare_cached(
            "SELECT input_hash, body FROM working_notes WHERE session_id=?1 AND version=?2 AND recipe=?3 AND length(CAST(body AS BLOB)) <= 65536"
        ).map_err(io::Error::other)?;
        stmt.query_map(params![key.session_id, key.version, key.recipe], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .and_then(Iterator::collect)
        .map_err(io::Error::other)
    }

    /// Keep only this complete summary's working set. A cancelled draft never replaces it.
    pub fn replace_working_notes(
        &self,
        key: DerivedKey<'_>,
        notes: &[(String, String)],
    ) -> io::Result<()> {
        let tx = self
            .connection()
            .unchecked_transaction()
            .map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM working_notes WHERE session_id=?1 AND version=?2 AND recipe=?3",
            params![key.session_id, key.version, key.recipe],
        )
        .map_err(io::Error::other)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO working_notes SELECT id,?2,?3,?4,?5 FROM sessions WHERE id=?1 AND active_version=?2"
            ).map_err(io::Error::other)?;
            for (hash, note) in notes {
                if hash.len() == 64 && note.len() <= 65536 {
                    stmt.execute(params![key.session_id, key.version, key.recipe, hash, note])
                        .map_err(io::Error::other)?;
                }
            }
        }
        tx.commit().map_err(io::Error::other)
    }

    pub fn passage_vectors(&self, key: EmbeddingKey<'_>) -> io::Result<HashMap<String, Vec<f32>>> {
        let mut vectors = HashMap::new();
        if !(1..=8192).contains(&key.dimensions) {
            return Ok(vectors);
        }
        let table = vector_table(key.dimensions);
        let sql = format!(
            "SELECT input_hash,vector FROM {table} WHERE session_id=?1 AND version=?2 AND recipe=?3 AND dimensions=?4 AND length(vector)=?4*4"
        );
        let mut stmt = self
            .connection()
            .prepare_cached(&sql)
            .map_err(io::Error::other)?;
        let mut rows = stmt
            .query(params![
                key.scope.session_id,
                key.scope.version,
                key.scope.recipe,
                key.dimensions as i64
            ])
            .map_err(io::Error::other)?;
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            let bytes = row
                .get_ref(1)
                .map_err(io::Error::other)?
                .as_blob()
                .map_err(io::Error::other)?;
            let (floats, remainder) = bytes.as_chunks::<4>();
            if !remainder.is_empty() {
                continue;
            }
            let vector: Vec<_> = floats.iter().copied().map(f32::from_le_bytes).collect();
            if vector.iter().all(|v| v.is_finite()) {
                vectors.insert(row.get(0).map_err(io::Error::other)?, vector);
            }
        }
        Ok(vectors)
    }

    pub fn put_passage_vectors(
        &self,
        key: EmbeddingKey<'_>,
        vectors: &[(String, Vec<f32>)],
    ) -> io::Result<()> {
        if !(1..=8192).contains(&key.dimensions) {
            return Err(io::Error::other("Invalid embedding dimensions"));
        }
        let tx = self
            .connection()
            .unchecked_transaction()
            .map_err(io::Error::other)?;
        {
            let table = vector_table(key.dimensions);
            let sql = format!(
                "INSERT INTO {table}(session_id,version,recipe,dimensions,input_hash,vector) SELECT id,?2,?3,?4,?5,?6 FROM sessions WHERE id=?1 AND active_version=?2 ON CONFLICT(session_id,version,recipe,dimensions,input_hash) DO UPDATE SET vector=excluded.vector"
            );
            let mut stmt = tx.prepare_cached(&sql).map_err(io::Error::other)?;
            for (fingerprint, vector) in vectors {
                if fingerprint.len() != 64
                    || vector.len() != key.dimensions
                    || !vector.iter().all(|v| v.is_finite())
                {
                    return Err(io::Error::other("Invalid passage embedding"));
                }
                let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
                stmt.execute(params![
                    key.scope.session_id,
                    key.scope.version,
                    key.scope.recipe,
                    key.dimensions as i64,
                    fingerprint,
                    bytes
                ])
                .map_err(io::Error::other)?;
            }
        }
        tx.commit().map_err(io::Error::other)
    }

    pub fn forget_passage_vectors(
        &self,
        key: EmbeddingKey<'_>,
        hashes: &[String],
    ) -> io::Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let tx = self
            .connection()
            .unchecked_transaction()
            .map_err(io::Error::other)?;
        {
            let table = vector_table(key.dimensions);
            let sql = format!(
                "DELETE FROM {table} WHERE session_id=?1 AND version=?2 AND recipe=?3 AND dimensions=?4 AND input_hash=?5"
            );
            let mut stmt = tx.prepare_cached(&sql).map_err(io::Error::other)?;
            for hash in hashes {
                stmt.execute(params![
                    key.scope.session_id,
                    key.scope.version,
                    key.scope.recipe,
                    key.dimensions as i64,
                    hash
                ])
                .map_err(io::Error::other)?;
            }
        }
        tx.commit().map_err(io::Error::other)
    }
}

fn vector_table(dimensions: usize) -> &'static str {
    if dimensions == 256 {
        "passage_vectors_256"
    } else {
        "passage_vectors"
    }
}
