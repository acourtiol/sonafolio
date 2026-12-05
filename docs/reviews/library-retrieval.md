# Local library retrieval

Sonafolio keeps each notebook authoritative. Transcripts, edits, notes, images, summaries and chat histories stay in their existing formats. A local library has a rebuildable SQLite database at `.sonafolio-index/index.sqlite3`, beside its `sessions/` directory. The database contains private plain text, OCR and derived data. Protect the library volume and its backups accordingly. Notebook export, backup and sharing continue to use their existing source files.

## Search and local inference

| Operation | Data and model use |
| --- | --- |
| Filter and exact library search | SQLite shortlists meetings. The established matcher checks projected and original transcript text, speakers and, in full search, OCR. Substrings and terms found on different lines retain their existing meaning. |
| Ask a meeting, collection or library | Search is scoped to the current meetings. Local lexical ranking and an installed local embedding model select passages independently. Reciprocal rank fusion combines their candidates. Exact questions about open action lists use saved action states and owners directly. |
| Answer evidence | The answer uses primary text. Transcript references carry a version, row or insertion identity and time. Notes have paragraph positions and byte ranges. Marked moments have IDs. Slide citations include the image fingerprint. Opening a citation checks it against the current source. A matching quotation confirms its location. A reviewer judges whether it supports the claim. |
| Summary | A short meeting fits in one prompt. Long transcripts are read chronologically. Working notes for unchanged blocks can be reused with the same model, prompt, context and language. The final summary is regenerated from the complete sequence. |
| Local embeddings | Background indexing reuses matching transcript vectors and computes missing text windows for the selected local model. Questions can use previously prepared vectors or continue with lexical evidence. Changing the model selects a different cache. |
| MCP and remote inference | Existing MCP permissions limit the set of meetings before index lookup. Its transcript search reopens each authorized primary transcript. Remote model requests use the established transcript scope. Private notes and slide OCR are available to local Ask. |

Opening a local library starts a resumable background scan. File changes schedule refreshes. A periodic scan catches missed notifications. Recording, foreground assistant work, related search and speaker detection take priority. **Clear search index** clears this library’s SQLite search data, and automatic backfill pauses for the open library. **Rebuild search index** starts a fresh scan. Reopening the library also resumes indexing. The related-passage feature retains its own model-specific cache for compatibility. If the catalog is unavailable, the desktop can search the source notebooks directly.

## Questions and citations

When a library question explicitly identifies one saved collection, Ask can search the current members of that collection. Cross-collection questions use the wider scope. Meeting and collection chats keep their selected scope. Open a source citation to see the transcript row, note, marked moment or slide it points to.

For local library questions, matching a distinctive meeting title helps an older recording reach the shortlist. When a question has several parts and asks for a particular kind of source, Ask can start with a smaller set of passages for the named subject. If any part remains unverified, the existing retry uses the wider set of passages. The answer reports which meetings supplied passages.

Ask checks quoted text against the current source. A code such as `Z-70` or an ISO date in a claim must be supported by the cited text. For distinct question parts, Ask checks their citations separately and identifies parts it could not verify. A matching quotation is a place to inspect the model’s interpretation.

The rebuildable catalog migrates existing 256-dimensional Gemma embeddings on its next writable open. It preserves saved embeddings, summary working notes, and search projections. SQLite reclaims the old vector pages when it can complete compaction.

The regular retrieval regression exercises the shipped SQLite ranker on 100 English and 100 French synthetic questions, including checks that results stay in the permitted meetings. Run it with `cargo test --locked -p sonafolio-assistant --test retrieval_fixtures`. To check citations with a local model in a single meeting and across a 30-meeting library, set `SONAFOLIO_TEST_ASSISTANT_EXE` and `SONAFOLIO_TEST_ASSISTANT_MODEL` and add `-- --ignored --test-threads=1` to that command. [Bilingual regression fixture](https://github.com/acourtiol/sonafolio/blob/main/crates/assistant/tests/fixtures/meeting-retrieval.zip)
