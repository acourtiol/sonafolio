use sonafolio_app_updates::runtimes::{RuntimePlatform::*, catalog};
fn main() -> std::io::Result<()> {
    let platform = match std::env::args().nth(1).as_deref() {
        Some("windows-x64") => WindowsX86_64,
        Some("windows-arm64") => WindowsAarch64,
        Some("macos-arm64") => MacosAarch64,
        Some("linux-x64") => LinuxX86_64,
        Some("linux-arm64") => LinuxAarch64,
        _ => panic!("expected a supported target"),
    };
    println!("{}", catalog::resolve(platform)?);
    Ok(())
}
