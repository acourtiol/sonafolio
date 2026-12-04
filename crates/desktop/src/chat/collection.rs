use super::{ChatScope, matters};

/// Narrow a library question only when it explicitly asks about one saved collection.
/// The panel keeps its original scope for chat history and for opening citations.
pub(super) fn for_question(scope: &ChatScope, question: &str) -> Option<(ChatScope, String)> {
    let ChatScope::Library { library } = scope else {
        return None;
    };
    let index = matters::list(library).ok()?;
    let words = words(question);
    let entry = named_collection(&words, &index)?;
    // The catalog can lag a rename. Confirm the label against the saved collection.
    let current = matters::open(library, &entry.id).ok().flatten()?;
    explicit_mention(&words, &current.name, current.reference.as_deref()).then(|| {
        (
            ChatScope::Matter {
                library: library.clone(),
                id: current.id,
            },
            current.name,
        )
    })
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn mentions<'a>(question: &'a [String], label: &str) -> impl Iterator<Item = usize> + 'a {
    let label = words(label);
    question
        .windows(label.len().max(1))
        .enumerate()
        .filter_map(move |(start, part)| (part == label).then_some(start))
}

fn explicit_mention(question: &[String], name: &str, reference: Option<&str>) -> bool {
    [Some(name), reference].into_iter().flatten().any(|label| {
        mentions(question, label).any(|start| {
            let preceding = &question[..start];
            preceding.last().is_some_and(|word| {
                matches!(
                    word.as_str(),
                    "for" | "pour" | "projet" | "project" | "collection" | "de" | "d"
                )
            })
        })
    })
}

fn named_collection<'a>(
    question: &[String],
    index: &'a matters::MatterIndex,
) -> Option<&'a matters::MatterIndexEntry> {
    if question.iter().any(|word| {
        matches!(
            word.as_str(),
            "compare"
                | "comparer"
                | "comparez"
                | "versus"
                | "vs"
                | "across"
                | "outside"
                | "except"
                | "excluding"
                | "other"
                | "others"
                | "sauf"
                | "hormis"
                | "autre"
                | "autres"
                | "excepté"
                | "hors"
                | "sans"
                | "not"
                | "pas"
        )
    }) {
        return None;
    }
    let mut matched = index.matters.iter().filter(|entry| {
        [Some(entry.name.as_str()), entry.reference.as_deref()]
            .into_iter()
            .flatten()
            .any(|label| mentions(question, label).next().is_some())
    });
    let entry = matched.next()?;
    (matched.next().is_none()
        && explicit_mention(question, &entry.name, entry.reference.as_deref()))
    .then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_collection_or_reference_must_be_unambiguous() {
        let mut index = matters::MatterIndex::default();
        for (id, name, reference) in [("a", "Atlas", "AX-12"), ("b", "Boréalys", "BR-14")] {
            index.matters.push(matters::MatterIndexEntry {
                id: id.into(),
                name: name.into(),
                reference: Some(reference.into()),
                ..Default::default()
            });
        }
        let identify =
            |query| named_collection(&words(query), &index).map(|entry| entry.id.as_str());
        assert_eq!(identify("Which bay was approved for Atlas?"), Some("a"));
        assert_eq!(identify("Quel quai pour le projet AX-12 ?"), Some("a"));
        assert_eq!(identify("Quelle est la salle de BORÉALYS ?"), Some("b"));
        for query in [
            "Is Atlas mentioned?",
            "For Atlasian?",
            "Compare Atlas and Boréalys",
            "Other options for Atlas?",
            "For Atlas or BR-14?",
        ] {
            assert_eq!(identify(query), None, "{query}");
        }
        index.matters.push(index.matters[0].clone());
        assert!(named_collection(&words("For Atlas?"), &index).is_none());
    }
}
