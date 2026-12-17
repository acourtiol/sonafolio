fn main() {
    if let Err(error) = sonafolio_mcp::cli::serve(std::env::args_os().skip(1)) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
