use std::{env, fs, path::PathBuf};

fn main() {
    embed_locales();
    println!("cargo:rerun-if-changed=windows.rc");
    println!("cargo:rerun-if-changed=../../assets/Sonafolio.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("windows.rc", ["sonafolio-desktop"], embed_resource::NONE)
            .manifest_required()
            .expect("compile the Sonafolio Windows icon");
    }
}

fn embed_locales() {
    println!("cargo:rerun-if-changed=locales");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("locales");
    let published = fs::read_to_string(root.join("published.txt")).expect("read published locales");
    let mut paths: Vec<_> = fs::read_dir(root)
        .expect("read desktop locales")
        .map(|entry| entry.expect("read locale file").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ftl"))
        .collect();
    paths.sort_unstable();
    for tag in published.split_whitespace() {
        assert!(
            paths
                .iter()
                .any(|path| path.file_stem().and_then(|stem| stem.to_str()) == Some(tag)),
            "missing published locale {tag}"
        );
    }
    let mut output = String::from(
        "const LOCALES: &[(&str, &str, bool)] = &[
",
    );
    for path in paths {
        let tag = path
            .file_stem()
            .unwrap()
            .to_str()
            .expect("UTF-8 locale tag");
        let published = published.split_whitespace().any(|locale| locale == tag);
        if !published {
            output.push_str("    #[cfg(any(test, debug_assertions))]\n");
        }
        output.push_str(&format!(
            "    ({tag:?}, include_str!({path:?}), {published}),
"
        ));
    }
    output.push_str(
        "];
",
    );
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("locales.rs"),
        output,
    )
    .expect("write embedded locale list");
}
