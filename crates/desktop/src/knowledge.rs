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
    s.split(|c:char| !c.is_alphanumeric()).map(str::to_lowercase).filter(|s| {
        s.chars().count()>=3 && s.chars().any(char::is_alphabetic) &&
        !"the and are our your you for that this have with from about then will would was been they their what how can just here there all should could has going let now yes but not get like need want meeting weekly update sync review team today agenda discussion des les avec réunion pour dans sur nous vous cette est une que qui pas sont plus tout comme aussi alors mais bien fait donc oui avoir était aux par va être point hebdo".split_whitespace().any(|w|w==s)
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
    text: String,
    current: Option<(u64, String)>,
    relation: Relation,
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
        let mut ids = BTreeSet::new();
        books.retain(|n| {
            !n.archived
                && n.id != self.exclude
                && n.started_at_utc
                    .as_deref()
                    .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                    .is_some_and(|d| d.timestamp() < self.before)
                && ids.insert(n.id.clone())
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
            for row in rows() {
                if !row.text.chars().any(|c| c.is_ascii_digit())
                    && !h.text.to_lowercase().contains("approv")
                    && !h.text.contains("valid")
                    && !h.text.contains("reject")
                {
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
pub(super) fn panel(hits: &[Evidence], can_add: bool, cx: &mut Context<Reader>) -> Div {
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
        if can_add {
            let quote = format!("{} · {label}\n{}", l.text("related-history"), e.text);
            actions = actions.child(button(
                ("include-prior", i),
                l.text("history-include").into(),
                move |r, c| r.append_reference(&quote, c),
                cx,
            ));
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
