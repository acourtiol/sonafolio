//! Embedded desktop strings. A selected locale falls back to the English catalog by key.
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use std::{
    collections::HashMap,
    sync::{LazyLock, OnceLock},
};
use unic_langid::LanguageIdentifier;

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Language(&'static str);

struct Catalog {
    bundle: FluentBundle<FluentResource>,
    plain: HashMap<String, String>,
}

static CATALOGS: LazyLock<Vec<OnceLock<Catalog>>> =
    LazyLock::new(|| LOCALES.iter().map(|_| OnceLock::new()).collect());

impl Language {
    pub(crate) const ENGLISH: Self = Self("en");
    pub(crate) const FRENCH: Self = Self("fr");

    pub(crate) fn tag(self) -> &'static str {
        self.0
    }

    pub(crate) fn is_french(self) -> bool {
        self == Self::FRENCH
    }

    pub(crate) fn published() -> impl Iterator<Item = Self> {
        LOCALES
            .iter()
            .filter(|(_, _, published)| *published)
            .map(|(tag, _, _)| Self(tag))
    }

    pub(crate) fn preview() -> Option<Self> {
        if cfg!(debug_assertions) {
            let tag = std::env::var("SONAFOLIO_PREVIEW_LOCALE").ok()?;
            return LOCALES
                .iter()
                .find(|(available, _, _)| tag.eq_ignore_ascii_case(available))
                .map(|(tag, _, _)| Self(tag));
        }
        None
    }

    pub(crate) fn preferred(locales: impl IntoIterator<Item = String>) -> Self {
        locales
            .into_iter()
            .find_map(|locale| Self::matching(&locale))
            .unwrap_or(Self::ENGLISH)
    }

    pub(crate) fn matching(tag: &str) -> Option<Self> {
        let tag = tag.split(['.', '@']).next()?.replace('_', "-");
        let locale = tag.parse::<LanguageIdentifier>().ok()?;
        let closest = |tag: &str| Self::published().find(|language| language.0 == tag);
        if let Some(exact) = closest(&locale.to_string()) {
            return Some(exact);
        }
        let base = locale.language.as_str();
        let script = locale.script.map(|script| script.to_string()).or_else(|| {
            if base != "zh" {
                return None;
            }
            Some(
                match locale.region.as_ref().map(|region| region.as_str()) {
                    Some("HK" | "MO" | "TW") => "Hant",
                    _ => "Hans",
                }
                .to_owned(),
            )
        });
        script
            .and_then(|script| closest(&format!("{base}-{script}")))
            .or_else(|| closest(base))
    }

    pub(crate) fn text(self, key: &'static str) -> &'static str {
        self.catalog()
            .plain
            .get(key)
            .or_else(|| Self::ENGLISH.catalog().plain.get(key))
            .map_or(key, String::as_str)
    }

    pub(crate) fn message(self, key: &'static str, values: &[(&str, String)]) -> String {
        let mut args = FluentArgs::with_capacity(values.len());
        for (name, value) in values {
            args.set(*name, value.as_str());
        }
        self.format(key, &args)
    }

    pub(crate) fn count(self, key: &'static str, count: usize) -> String {
        let mut args = FluentArgs::new();
        args.set("count", count);
        self.format(key, &args)
    }

    fn format(self, key: &str, args: &FluentArgs<'_>) -> String {
        self.catalog()
            .format(key, Some(args))
            .or_else(|| Self::ENGLISH.catalog().format(key, Some(args)))
            .unwrap_or_else(|| key.to_owned())
    }

    fn catalog(self) -> &'static Catalog {
        let index = LOCALES
            .iter()
            .position(|(tag, _, _)| *tag == self.0)
            .expect("language was selected from embedded catalogs");
        CATALOGS[index].get_or_init(|| Catalog::new(self.0, LOCALES[index].1))
    }
}

impl Catalog {
    fn new(tag: &str, source: &str) -> Self {
        let mut bundle = FluentBundle::new_concurrent(vec![tag.parse().expect("valid locale tag")]);
        bundle.set_use_isolating(false);
        let resource = FluentResource::try_new(source.to_owned()).expect("valid Fluent catalog");
        let keys: Vec<_> = resource
            .entries()
            .filter_map(|entry| match entry {
                fluent_syntax::ast::Entry::Message(message) => Some(message.id.name.to_owned()),
                _ => None,
            })
            .collect();
        bundle
            .add_resource(resource)
            .expect("unique localization keys");
        let mut catalog = Self {
            bundle,
            plain: HashMap::new(),
        };
        catalog.plain = keys
            .into_iter()
            .filter_map(|key| {
                let value = catalog.format(&key, None)?;
                Some((key, value))
            })
            .collect();
        catalog
    }

    fn format(&self, key: &str, args: Option<&FluentArgs<'_>>) -> Option<String> {
        let message = self.bundle.get_message(key)?;
        let mut errors = Vec::new();
        let text = self
            .bundle
            .format_pattern(message.value()?, args, &mut errors);
        errors.is_empty().then(|| text.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};
    use std::collections::{BTreeMap, BTreeSet};

    fn variables<'a>(pattern: &Pattern<&'a str>, found: &mut BTreeSet<&'a str>) {
        fn inline<'a>(expression: &InlineExpression<&'a str>, found: &mut BTreeSet<&'a str>) {
            if let InlineExpression::VariableReference { id } = expression {
                found.insert(id.name);
            }
        }

        for element in &pattern.elements {
            if let PatternElement::Placeable { expression } = element {
                match expression {
                    Expression::Inline(expression) => inline(expression, found),
                    Expression::Select { selector, variants } => {
                        inline(selector, found);
                        for variant in variants {
                            variables(&variant.value, found);
                        }
                    }
                }
            }
        }
    }

    fn messages<'a>(tag: &str, source: &'a str) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
        let locale: LanguageIdentifier = tag.parse().expect("locale tag must be valid");
        assert_eq!(tag, locale.to_string(), "catalog tags use canonical casing");
        let resource = fluent_syntax::parser::parse(source)
            .unwrap_or_else(|(_, errors)| panic!("{tag}: {errors:?}"));
        let mut messages = BTreeMap::new();
        for entry in resource.body {
            if let Entry::Message(message) = entry {
                let key = message.id.name;
                let pattern = message.value.expect("messages have a value");
                let mut names = BTreeSet::new();
                variables(&pattern, &mut names);
                assert!(
                    messages.insert(key, names).is_none(),
                    "{tag}: duplicate {key}"
                );
            }
        }
        messages
    }

    #[test]
    fn embedded_catalogs_have_valid_keys_and_placeholders() {
        let english = messages(
            "en",
            LOCALES.iter().find(|(tag, _, _)| *tag == "en").unwrap().1,
        );
        for &(tag, source, published) in LOCALES {
            let translated = messages(tag, source);
            let catalog = Catalog::new(tag, source);
            for (key, names) in &translated {
                assert_eq!(
                    english.get(key),
                    Some(names),
                    "{tag}: invalid key or variables for {key}"
                );
                let mut args = FluentArgs::new();
                for &name in names {
                    args.set(name, 2);
                }
                assert!(
                    catalog.format(key, Some(&args)).is_some(),
                    "{tag}: cannot format {key}"
                );
            }
            if published {
                assert_eq!(
                    translated.len(),
                    english.len(),
                    "{tag}: complete the catalog before publishing"
                );
            }
        }
    }

    #[test]
    fn published_controls_use_plain_labels() {
        for language in Language::published() {
            for key in [
                "companion-catch-up",
                "companion-explain",
                "setup-confirm-size",
            ] {
                let label = language.message(key, &[("size", "1 GB".into())]);
                assert!(!label.contains(['·', '→', '←']), "{key}: {label}");
                if key == "setup-confirm-size" {
                    assert!(label.contains("1 GB"));
                }
            }
        }
    }

    #[test]
    fn locale_selection_and_plural_messages() {
        assert_eq!(Language::matching("fr_CA.UTF-8"), Some(Language::FRENCH));
        assert_eq!(Language::matching("en-GB"), Some(Language::ENGLISH));
        assert_eq!(Language::matching("invalid"), None);
        assert_eq!(
            Language::FRENCH.count("library-match-count", 1),
            "1 réunion trouvée"
        );
        assert_eq!(
            Language::FRENCH.count("library-match-count", 4),
            "4 réunions trouvées"
        );
        assert_eq!(
            Language::ENGLISH.count("library-match-count", 0),
            "No exact matches"
        );
    }
}
