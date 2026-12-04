use localscribe_library_index::{LibraryIndex, PassageSource, RankedPassage};
use localscribe_notebook::{Notebook, NotebookListing};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    sync::atomic::AtomicBool,
};
use zip::ZipArchive;

const FIXTURE: &[u8] = include_bytes!("fixtures/meeting-retrieval.zip");
#[derive(Debug, Deserialize)]
struct Gold {
    meeting: String,
    source: String,
    quote: String,
}

#[derive(Debug, Deserialize)]
struct Case {
    id: String,
    language: String,
    question: String,
    meetings: Vec<String>,
    required: Vec<Gold>,
    unanswerable: bool,
}

fn source_name(source: PassageSource) -> &'static str {
    match source {
        PassageSource::Transcript => "transcript",
        PassageSource::Slide => "slide",
        PassageSource::Note => "note",
        PassageSource::Moment => "moment",
    }
}

fn has_gold(passage: &RankedPassage, gold: &Gold) -> bool {
    passage.session_id == gold.meeting
        && source_name(passage.source) == gold.source
        && passage.text.contains(&gold.quote)
}

fn fixture() -> (tempfile::TempDir, Vec<Case>) {
    let temporary = tempfile::tempdir().unwrap();
    // The source is the fixed repository fixture, and extraction stays in a new private directory.
    ZipArchive::new(Cursor::new(FIXTURE))
        .unwrap()
        .extract(temporary.path())
        .unwrap();
    let cases_path = temporary.path().join("cases.jsonl");
    let cases = fs::read_to_string(cases_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (temporary, cases)
}

#[test]
fn sqlite_ranked_retrieval_covers_authorized_bilingual_fixture() {
    let (temporary, cases) = fixture();
    let library_path = temporary.path().join("library");
    assert_eq!(
        cases.len(),
        200,
        "fixture should retain all labelled requests"
    );
    assert_eq!(
        cases.iter().filter(|case| case.language == "en").count(),
        100
    );
    assert_eq!(
        cases.iter().filter(|case| case.language == "fr").count(),
        100
    );
    assert!(cases.iter().all(|case| !case.question.trim().is_empty()));
    assert_eq!(cases.iter().filter(|case| case.unanswerable).count(), 20);

    let listings = Notebook::discover(&library_path).unwrap();
    let by_id: HashMap<_, _> = listings
        .iter()
        .map(|listing| (listing.id.as_str(), listing))
        .collect();
    let denied: HashSet<_> = listings
        .iter()
        .filter(|listing| listing.id.ends_with("-restricted"))
        .map(|listing| listing.id.as_str())
        .collect();
    assert!(
        !denied.is_empty(),
        "fixture needs real restricted notebooks"
    );

    let mut index = LibraryIndex::open(&library_path).unwrap();
    let coverage = index.reconcile(&listings, &AtomicBool::new(false)).unwrap();
    assert_eq!(coverage.failed, 0, "{coverage:?}");
    assert_eq!(coverage.indexed, listings.len(), "{coverage:?}");

    let mut gold_found = 0;
    let mut gold_total = 0;
    for case in &cases {
        let scope_ids: HashSet<_> = case.meetings.iter().map(String::as_str).collect();
        assert_eq!(
            scope_ids.len(),
            case.meetings.len(),
            "duplicate scope in {}",
            case.id
        );
        assert!(
            scope_ids.is_disjoint(&denied),
            "denied notebook in scope {}",
            case.id
        );
        let scope: Vec<NotebookListing> = case
            .meetings
            .iter()
            .map(|id| {
                (*by_id
                    .get(id.as_str())
                    .unwrap_or_else(|| panic!("unknown meeting {id} in {}", case.id)))
                .clone()
            })
            .collect();
        // The Ask/chat retrieval paths request up to 80 lexical passages before evidence
        // selection. Keep top-10 as a diagnostic alongside that production candidate window.
        let ranked = index.ranked(&case.question, &scope, false, 80).unwrap();
        assert!(
            ranked
                .iter()
                .all(|passage| scope_ids.contains(passage.session_id.as_str())
                    && !denied.contains(passage.session_id.as_str())),
            "retrieval escaped authorized scope for {}",
            case.id
        );
        for gold in &case.required {
            gold_total += 1;
            if ranked
                .iter()
                .take(10)
                .any(|passage| has_gold(passage, gold))
            {
                gold_found += 1;
            }
        }
    }
    assert_eq!(gold_total, 230);
    println!(
        "SQLite lexical retrieval found {gold_found}/{gold_total} gold sources in top 10 (query limit 80)"
    );
    assert!(
        gold_found >= 205,
        "regression from the 205/230 baseline: {gold_found}/{gold_total}"
    );
}

#[test]
#[ignore = "requires LOCALSCRIBE_TEST_ASSISTANT_EXE and LOCALSCRIBE_TEST_ASSISTANT_MODEL"]
fn local_meeting_answer_cites_the_spoken_location_and_the_projected_bay() {
    use localscribe_assistant::{SummaryRuntime, evidence::current_annotation_sources, question};
    use std::{env, path::PathBuf};

    let (temporary, cases) = fixture();
    let case = cases.iter().find(|c| c.id == "project00-handover").unwrap();
    let folder = temporary.path().join("library/sessions/project00-review");
    let book = Notebook::open(&folder).unwrap();
    let sources = current_annotation_sources(&book, &Notebook::read_annotations(&folder).unwrap());
    let model = PathBuf::from(env::var_os("LOCALSCRIBE_TEST_ASSISTANT_MODEL").unwrap());
    let runtime = SummaryRuntime::new(env::var_os("LOCALSCRIBE_TEST_ASSISTANT_EXE").unwrap());
    let (log, _) = question::answer_with_retrieval(
        question::QuestionRequest {
            scope_dir: &folder,
            notebooks: std::slice::from_ref(&book),
            unavailable_session_ids: &[],
            thread_id: None,
            question: &case.question,
            model_path: &model,
            model_sha256: None,
            model_context: 8192,
        },
        &sources,
        &[],
        &runtime,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    assert_atlas_handover(&log.chats[0].turns[0]);
}

fn assert_atlas_handover(turn: &localscribe_assistant::chat_store::ChatTurn) {
    for (kind, facts) in [("", &["Lisbonne", "R-210"][..]), ("slide", &["Z-70"][..])] {
        assert!(
            turn.lines.iter().any(|line| {
                line.is_claim
                    && !line.unverifiable
                    && facts.iter().all(|fact| line.text.contains(fact))
                    && line.chips.iter().any(|chip| {
                        chip.verified
                            && chip.evidence.as_ref().is_some_and(|evidence| {
                                evidence.session_id == "project00-review"
                                    && evidence.source_kind == kind
                            })
                    })
            }),
            "Missing {facts:?} with a verified source: {}",
            turn.answer_markdown
        );
    }
}

#[test]
#[ignore = "requires LOCALSCRIBE_TEST_ASSISTANT_EXE and LOCALSCRIBE_TEST_ASSISTANT_MODEL"]
fn local_library_answer_recovers_the_atlas_handover_among_competing_projects() {
    use localscribe_assistant::{
        SummaryRuntime, evidence::current_annotation_sources, question, retrieval,
    };
    use std::{env, path::PathBuf};

    let (temporary, cases) = fixture();
    let library = temporary.path().join("library");
    let case = cases.iter().find(|c| c.id == "project00-handover").unwrap();
    let cancel = AtomicBool::new(false);
    let mut listings = Notebook::discover(&library).unwrap();
    listings.sort_by(|a, b| b.started_at_utc.cmp(&a.started_at_utc));
    let searched: Vec<_> = listings.iter().map(|listing| listing.id.clone()).collect();
    assert_eq!(searched.len(), 30);
    let mut index = LibraryIndex::open(&library).unwrap();
    assert_eq!(index.reconcile(&listings, &cancel).unwrap().indexed, 30);
    let ranks = index.ranked(&case.question, &listings, false, 80).unwrap();
    let mut selected = retrieval::ranked_notebooks(&listings, &ranks, Some(&case.question));
    for listing in &listings {
        if selected.len() >= 12 {
            break;
        }
        if !selected.iter().any(|entry| listing.id == entry.id) {
            selected.push(listing.clone());
        }
    }
    let omitted: Vec<_> = searched
        .iter()
        .filter(|id| !selected.iter().any(|entry| &entry.id == *id))
        .cloned()
        .collect();
    let books: Vec<_> = selected
        .iter()
        .map(|listing| Notebook::open(&listing.path).unwrap())
        .collect();
    let sources: Vec<_> = selected
        .iter()
        .zip(&books)
        .flat_map(|(listing, book)| {
            current_annotation_sources(book, &Notebook::read_annotations(&listing.path).unwrap())
        })
        .collect();
    let model = PathBuf::from(env::var_os("LOCALSCRIBE_TEST_ASSISTANT_MODEL").unwrap());
    let runtime = SummaryRuntime::new(env::var_os("LOCALSCRIBE_TEST_ASSISTANT_EXE").unwrap());
    let (log, _) = question::answer_with_retrieval_coverage(
        question::QuestionRequest {
            scope_dir: temporary.path(),
            notebooks: &books,
            unavailable_session_ids: &[],
            thread_id: None,
            question: &case.question,
            model_path: &model,
            model_sha256: None,
            model_context: 8192,
        },
        &sources,
        &ranks,
        question::RetrievalCoverage {
            searched_session_ids: &searched,
            omitted_session_ids: &omitted,
            ..Default::default()
        },
        &runtime,
        &cancel,
        |_| {},
    )
    .unwrap();
    let turn = &log.chats[0].turns[0];
    assert_eq!(turn.searched_session_ids.len(), 30);
    assert!(turn.searched_collection.is_none());
    assert_eq!(
        turn.included_session_ids.len() + turn.omitted_session_ids.len(),
        30
    );
    assert_atlas_handover(turn);
    println!("{}", turn.answer_markdown);
    println!("{}", turn.disclosure.as_deref().unwrap_or_default());
}
