use std::collections::BTreeSet;

// Only use product names when the installed driver cannot report the ISA.
const ADAPTERS: &[(&str, &[&str])] = &[
    ("gfx1201", &["rx 9070", "r9700"]),
    ("gfx1200", &["rx 9060"]),
    ("gfx1150", &["890m", "880m"]),
    ("gfx1151", &["8060s", "8060", "8050s", "8040s"]),
    ("gfx1103", &["780m", "760m", "740m"]),
];

pub fn architecture(adapters: &[String], architectures: &[String]) -> Option<&'static str> {
    let by_name: BTreeSet<_> = ADAPTERS
        .iter()
        .filter_map(|(isa, products)| {
            adapters
                .iter()
                .any(|adapter| {
                    let name = adapter.to_ascii_lowercase();
                    products.iter().any(|product| name.contains(product))
                })
                .then_some(*isa)
        })
        .collect();
    if architectures.is_empty() {
        return (by_name.len() == 1)
            .then(|| by_name.first().copied())
            .flatten();
    }
    let mut by_driver = BTreeSet::new();
    for isa in architectures {
        let supported = ADAPTERS
            .iter()
            .map(|(isa, _)| *isa)
            .find(|candidate| candidate.eq_ignore_ascii_case(isa))?;
        by_driver.insert(supported);
    }
    if by_driver.len() != 1 || (!by_name.is_empty() && by_name != by_driver) {
        return None;
    }
    by_driver.first().copied()
}
