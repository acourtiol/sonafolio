//! Evidence stays in the library index. Only an explicit review creates a new summary revision.
use crate::{Reader, appearance::language, button, semantic_search};
use gpui::{Context, Div, FontWeight, div, prelude::*};
use sonafolio_assistant::TranscriptLine;
use sonafolio_library_index::{LibraryIndex, PassageSource};
use sonafolio_notebook::NotebookListing;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::AtomicBool,
};

fn terms(s: &str) -> impl Iterator<Item = String> + '_ {
    static STOP: std::sync::LazyLock<BTreeSet<&str>> = std::sync::LazyLock::new(|| {
        concat!("the and are our your you for that this have with from about then will would was been they their ",
        "what how can just here there all should could has going let now yes but not get like need want meeting ",
        "weekly update sync review team today agenda discussion des les avec réunion pour dans sur nous vous cette ",
        "est une que qui pas sont plus tout comme aussi alors mais bien fait donc oui avoir était aux par va être point hebdo")
        .split_whitespace().collect()
    });
    s.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|s| {
            s.chars().count() >= 3
                && s.chars().any(char::is_alphabetic)
                && !STOP.contains(s.as_str())
        })
}

fn query(title: &str, texts: impl Iterator<Item = impl AsRef<str>>) -> Vec<String> {
    let mut scores = BTreeMap::new();
    for word in terms(title).take(8) {
        scores.insert(word, 20usize);
    }
    for text in texts {
        for word in terms(text.as_ref()).take(128).filter(|w| w.len() <= 64) {
            if scores.len() < 16000 || scores.contains_key(&word) {
                *scores.entry(word).or_default() += 1;
            }
        }
    }
    let mut ranked: Vec<_> = scores.into_iter().collect();
    ranked.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    ranked.into_iter().take(18).map(|(w, _)| w).collect()
}

#[derive(PartialEq, Debug, Clone, Copy)]
enum Relation {
    Related,
    Check,
    Changed,
    Proposal,
}
fn compare(old: &str, new: &str) -> Relation {
    let a = old.to_lowercase();
    let b = new.to_lowercase();
    let words = |s: &str| terms(s).collect::<BTreeSet<_>>();
    let x = words(&a);
    let y = words(&b);
    let common = x.intersection(&y).collect::<Vec<_>>();
    let measures = [
        "budget",
        "deadline",
        "price",
        "cost",
        "date",
        "launch",
        "delivery",
        "prix",
        "coût",
        "livraison",
        "lancement",
        "échéance",
        "capacity",
        "capacité",
    ];
    let decision = |w: &BTreeSet<String>| {
        if w.iter()
            .any(|s| matches!(s.as_str(), "rejected" | "refusé" | "cancelled" | "annulé"))
        {
            -1
        } else if w.iter().any(|s| {
            matches!(
                s.as_str(),
                "approved" | "accepté" | "validé" | "confirmed" | "confirmé"
            )
        }) {
            1
        } else {
            0
        }
    };
    let unit = |s: &str| {
        [
            "€", "$", "£", "%", "usd", "eur", "gbp", "days", "jours", "hours", "heures", "kg",
        ]
        .into_iter()
        .find(|u| s.contains(u))
    };
    let number = |s: &str| {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (left, right) = (number(&a), number(&b));
    let conflict = common.iter().any(|w| measures.contains(&w.as_str()))
        && left.len() == 1
        && right.len() == 1
        && left != right
        && unit(&a) == unit(&b);
    if common.len() < 2
        || !common.iter().any(|w| {
            !measures.contains(&w.as_str())
                && !matches!(
                    w.as_str(),
                    "approved"
                        | "confirmed"
                        | "validé"
                        | "eur"
                        | "usd"
                        | "days"
                        | "jours"
                        | "final"
                        | "project"
                        | "projet"
                )
        })
        || !(conflict || decision(&x) * decision(&y) == -1)
    {
        return Relation::Related;
    }
    if a.contains('?')
        || b.contains('?')
        || x.union(&y).any(|s| {
            matches!(
                s.as_str(),
                "proposed"
                    | "proposal"
                    | "maybe"
                    | "suggest"
                    | "propose"
                    | "proposition"
                    | "pourrait"
            )
        })
    {
        Relation::Proposal
    } else if y.iter().any(|s| {
        matches!(
            s.as_str(),
            "revised"
                | "changed"
                | "instead"
                | "updated"
                | "corrected"
                | "remplace"
                | "révisé"
                | "corrigé"
                | "désormais"
        )
    }) {
        Relation::Changed
    } else {
        Relation::Check
    }
}

pub(super) struct Evidence {
    pub listing: NotebookListing,
    at: Option<u64>,
    pub text: String,
    current: Option<(u64, String)>,
    relation: Relation,
}
impl Evidence {
    pub fn needs_review(&self) -> bool {
        self.relation != Relation::Related
    }
}
pub(super) struct Search<'a> {
    pub root: &'a Path,
    pub before: i64,
    pub exclude: &'a str,
    pub semantic: Option<&'a semantic_search::Configuration>,
    pub cancel: &'a AtomicBool,
}
impl Search<'_> {
    pub fn find(
        &self,
        mut books: Vec<NotebookListing>,
        title: &str,
        agenda: &str,
        lines: &[TranscriptLine],
    ) -> Vec<Evidence> {
        let Ok(index) = LibraryIndex::open_read_only(self.root) else {
            return vec![];
        };
        let mut ids = BTreeMap::new();
        for book in &books {
            *ids.entry(book.id.clone()).or_insert(0usize) += 1;
        }
        books.retain(|n| {
            !n.archived
                && n.id != self.exclude
                && n.started_at_utc
                    .as_deref()
                    .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                    .is_some_and(|d| d.timestamp() < self.before)
                && ids.get(&n.id) == Some(&1)
        });
        let rows = || lines.iter().filter(|l| !l.marker);
        let keys = query(
            title,
            std::iter::once(agenda).chain(rows().map(|l| l.text.as_str())),
        );
        if keys.is_empty() || books.is_empty() {
            return vec![];
        }
        let q = keys.join(" ");
        let mut hits = index.ranked(&q, &books, false, 80).unwrap_or_default();
        if let Some(config) = self.semantic
            && let Ok(v) = semantic_search::ask_ranks(config, self.root, &books, &q, self.cancel)
        {
            hits = semantic_search::fuse_ask(hits, v, 80);
        }
        let mut seen = BTreeSet::new();
        let mut results = vec![];
        for h in hits {
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return vec![];
            }
            if h.source == PassageSource::Note || seen.contains(&h.session_id) {
                continue;
            }
            let Some(book) = books.iter().find(|n| n.id == h.session_id) else {
                continue;
            };
            let words = terms(&h.text).collect::<BTreeSet<_>>();
            let shared = keys.iter().filter(|k| words.contains(*k)).count();
            if shared < 2
                && !(shared == 1 && terms(title).any(|w| words.contains(&w) && w.len() >= 5))
            {
                continue;
            }
            if !matches!(index.source_state(book),Ok(Some((v,_))) if v==h.version_id) {
                continue;
            }
            let mut relation = Relation::Related;
            let mut current = None;
            let has_status = words.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "approved"
                        | "accepté"
                        | "validé"
                        | "confirmed"
                        | "confirmé"
                        | "rejected"
                        | "refusé"
                        | "cancelled"
                        | "annulé"
                )
            });
            for row in rows() {
                if !row.text.chars().any(|c| c.is_ascii_digit()) && !has_status {
                    continue;
                }
                relation = compare(&h.text, &row.text);
                if relation != Relation::Related {
                    current = Some((row.at_ms, row.text.chars().take(500).collect()));
                    break;
                }
            }
            seen.insert(h.session_id);
            results.push(Evidence {
                listing: book.clone(),
                at: h.start_ms,
                text: h.text.chars().take(500).collect(),
                current,
                relation,
            });
            if results.len() == 5 {
                break;
            }
        }
        results.sort_by_key(|e| e.relation == Relation::Related);
        results
    }
}
fn stamp(ms: u64) -> String {
    format!("{}:{:02}", ms / 60000, ms / 1000 % 60)
}
pub(super) fn panel(
    hits: &[Evidence],
    drive: &crate::drive::Drive,
    can_add: bool,
    cx: &mut Context<Reader>,
) -> Div {
    let l = language(cx);
    let mut panel = div().flex().flex_col().gap_2().child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(l.text("related-history")),
    );
    for (i, e) in hits.iter().enumerate() {
        let path = e.listing.path.clone();
        let at = e.at;
        let label = format!(
            "{} · {} {}",
            e.listing.title,
            e.listing
                .started_at_utc
                .as_deref()
                .and_then(|d| d.get(..10))
                .unwrap_or_default(),
            at.map(stamp).unwrap_or_default()
        );
        let mut card = div()
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .child(div().font_weight(FontWeight::MEDIUM).child(label.clone()))
            .child(e.text.clone());
        if let Some((ms, text)) = &e.current {
            let kind = l.text(match e.relation {
                Relation::Changed => "history-change",
                Relation::Proposal => "history-proposal",
                _ => "history-check",
            });
            card = card
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{kind} · {}", stamp(*ms))),
                )
                .child(text.clone());
        }
        let mut actions = crate::controls::action_row().child(button(
            ("prior", i),
            l.text("history-open").into(),
            move |r, c| r.open_tool_session_at(path.clone(), None, at, c),
            cx,
        ));
        let quote = format!("{} · {label}\n{}", l.text("related-history"), e.text);
        let reference = quote.clone();
        actions = actions.child(button(
            ("context-summary", i),
            l.text("summary-context").into(),
            move |r, c| r.run_summary(false, Some(reference.clone()), c),
            cx,
        ));
        if can_add {
            actions = actions.child(button(
                ("include-prior", i),
                l.text("history-include").into(),
                move |r, c| r.append_reference(&quote, c),
                cx,
            ));
        }
        if let Some(root) = sonafolio_notebook::vocabulary::session_library(&e.listing.path)
            && let Some(files) = drive
                .links
                .get(&crate::drive::key(root, "session", &e.listing.id))
        {
            for (j, file) in files.iter().take(3).enumerate() {
                if let Some(url) = file.url() {
                    let reference = format!("{label} · {}\n{url}", file.name);
                    let mut row = crate::controls::action_row().child(button(
                        ("prior-drive", i * 3 + j),
                        l.text("drive-open").into(),
                        move |_, c| c.open_url(&url),
                        cx,
                    ));
                    if can_add {
                        row = row.child(button(
                            ("prior-drive-link", i * 3 + j),
                            l.text("drive-add-link").into(),
                            move |r, c| r.append_reference(&reference, c),
                            cx,
                        ));
                    }
                    card = card.child(div().child(file.name.clone())).child(row);
                }
            }
        }
        panel = panel.child(card.child(actions.child(button(
            ("dismiss-prior", i),
            l.text("history-dismiss").into(),
            move |r, c| r.dismiss_history(i, c),
            cx,
        ))));
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_need_shared_subject_and_measure() {
        assert_eq!(
            compare("Atlas budget 500 EUR", "Atlas budget 600 EUR"),
            Relation::Check
        );
        assert_eq!(
            compare("Atlas budget 500 EUR", "Orion budget 600 EUR"),
            Relation::Related
        );
        assert_eq!(
            compare("Atlas budget 500 EUR", "Atlas budget 500 USD"),
            Relation::Related
        );
        assert_eq!(
            compare("Budget Atlas 500 €", "Budget Atlas révisé 600 €"),
            Relation::Changed
        );
        assert_eq!(
            compare("Atlas launch date 12", "Proposed Atlas launch date 13"),
            Relation::Proposal
        );
    }
}

#[cfg(test)]
fn exercise_library(size: usize) {
    use sonafolio_notebook::Notebook;
    use std::fs;
    let library = tempfile::tempdir().unwrap();
    let root = library.path();
    for i in 0..size {
        let dir = root.join(format!("sessions/book{i}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("session.json"),format!(r#"{{"schemaVersion":4,"id":"book{i}","startedAtUtc":"2026-12-01T10:00:00Z","endedAtUtc":"2026-12-01T11:00:00Z","activeVersion":"v1","app":"Meet"}}"#)).unwrap();
        fs::write(
            dir.join("meta.json"),
            r#"{"schemaVersion":2,"title":"Other team"}"#,
        )
        .unwrap();
        let text = if i < 4 {
            "Atlas budget 450 EUR"
        } else {
            "Quarterly team meeting"
        };
        fs::write(dir.join("transcript.jsonl"),format!(r#"{{"seq":1,"kind":"segment","source":"Local","startMs":1000,"endMs":2000,"text":"{text}"}}"#)).unwrap();
    }
    let mut books = Notebook::discover(root).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(books.len(), size);
    let mut index = LibraryIndex::open(root).unwrap();
    let report = index.reconcile(&books, &cancel).unwrap();
    assert_eq!(report.failed, 0);
    for b in &mut books {
        if b.id == "book1" {
            b.archived = true
        }
        if b.id == "book2" {
            b.started_at_utc = Some("2027-01-01T00:00:00Z".into())
        }
    }
    let started = std::time::Instant::now();
    let hits = Search {
        root,
        before: 1800000000 - 2000000,
        exclude: "book3",
        semantic: None,
        cancel: &cancel,
    }
    .find(
        books,
        "Weekly",
        "",
        &[TranscriptLine {
            at_ms: 5000,
            speaker: String::new(),
            text: "Atlas budget 500 EUR".into(),
            marker: false,
        }],
    );
    eprintln!("{size} meetings, retrieval {:?}", started.elapsed());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].listing.id, "book0");
    assert_eq!(hits[0].relation, Relation::Check);
    assert_eq!(hits[0].at, Some(1000));
}
#[test]
fn cross_series_evidence_excludes_current_future_and_archived() {
    exercise_library(8)
}
#[test]
#[ignore = "local library retrieval benchmark"]
fn benchmark_topic_retrieval() {
    exercise_library(1000)
}
