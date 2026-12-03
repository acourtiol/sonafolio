use localscribe_mcp::{Client, Corpus, SemanticConfig, protocol};
use localscribe_notebook::vocabulary::store::user_settings_dir;
use localscribe_speech::catalog::EmbeddingModel;
use serde::Deserialize;
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "localscribe-mcp [--client custom|claude-desktop|gemini-cli] [--storage-root FOLDER] [--embedding-server EXE --embedding-weights MODEL --embedding-model ID --cache-directory FOLDER]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let mut profile = None;
    let (mut root, mut server, mut weights, mut model, mut cache) = (None, None, None, None, None);
    while let Some(flag) = args.next() {
        let destination = match flag.to_str() {
            Some("--help" | "-h") => {
                eprintln!("{HELP}");
                return Ok(());
            }
            Some("--storage-root") => &mut root,
            Some("--client") => &mut profile,
            Some("--embedding-server") => &mut server,
            Some("--embedding-weights") => &mut weights,
            Some("--embedding-model") => &mut model,
            Some("--cache-directory") => &mut cache,
            _ => return Err(format!("Unknown Sonafolio MCP option. {HELP}")),
        };
        if destination.is_some() {
            return Err("Supply each Sonafolio MCP option once.".into());
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty() && !value.to_string_lossy().starts_with("--"))
            .ok_or_else(|| format!("Option {} requires a value.", flag.to_string_lossy()))?;
        *destination = Some(PathBuf::from(value));
    }

    let root = root
        .or_else(default_root)
        .ok_or("Pass --storage-root with the local recording library.")?;
    let semantic = match (server, weights, model, cache) {
        (None, None, None, None) => None,
        (Some(executable), Some(weights), Some(model), Some(cache_root)) => {
            let model = EmbeddingModel::ALL
                .into_iter()
                .find(|candidate| model.as_os_str() == candidate.component_id())
                .ok_or("Unknown Sonafolio embedding model.")?;
            Some(SemanticConfig {
                executable,
                weights,
                cache_root,
                model,
            })
        }
        _ => return Err("Pass all four options for local semantic search.".into()),
    };
    let client = match profile {
        None => Client::Custom,
        Some(profile) => profile
            .to_str()
            .and_then(Client::parse)
            .ok_or("Unknown MCP client profile.")?,
    };
    let corpus = Corpus::new(root, semantic).with_client(client);
    protocol::serve(io::stdin().lock(), io::stdout(), &corpus).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    recording_library: Option<PathBuf>,
}

fn default_root() -> Option<PathBuf> {
    user_settings_dir()
        .and_then(|directory| load_recording_folder(&directory.join("settings.json")))
        .or_else(|| env::var_os("LOCALSCRIBE_RECORDINGS").map(PathBuf::from))
        .or_else(|| {
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| localscribe_notebook::default_library(&PathBuf::from(home)))
        })
}

fn load_recording_folder(path: &Path) -> Option<PathBuf> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    const LIMIT: u64 = 1024 * 1024;
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice::<Settings>(&bytes)
        .ok()?
        .recording_library
}
