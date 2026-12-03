use localscribe_library_sync::Library;
use std::{env, io, path::Path};
use uuid::Uuid;

fn id(value: &str) -> io::Result<Uuid> {
    Uuid::parse_str(value).map_err(io::Error::other)
}

fn run() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() == 2 && (args[1] == "init" || args[1] == "discover") {
        let root = Path::new(&args[0]);
        if args[1] == "init" {
            println!("{}", Library::initialize(root)?.library_id);
        } else {
            println!("{}", Library::open(root)?.library_id);
        }
        return Ok(());
    }
    if args.len() < 4 {
        return Err(io::Error::other(
            "usage: localscribe-sync <shared-folder> <library-uuid> <item-uuid> <heads|publish-session|publish-matter|apply|resolve> [arguments]",
        ));
    }
    let library = Library::open(Path::new(&args[0]))?;
    if library.library_id != id(&args[1])? {
        return Err(io::Error::other(
            "library identifier does not match the selected folder",
        ));
    }
    let item = id(&args[2])?;
    match args[3].as_str() {
        "heads" if args.len() == 4 => {
            for revision in library.heads(item)? {
                println!("{}", revision.revision_id);
            }
        }
        "publish-session" | "publish-matter" if (5..=6).contains(&args.len()) => {
            let source = Path::new(&args[4]);
            let marker = if args[3] == "publish-session" {
                "session.json"
            } else {
                "matter.json"
            };
            let metadata: serde_json::Value =
                serde_json::from_reader(std::fs::File::open(source.join(marker))?)
                    .map_err(io::Error::other)?;
            if metadata
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .is_none()
            {
                return Err(io::Error::other("source has no valid identifier"));
            }
            if marker == "session.json"
                && metadata
                    .get("endedAtUtc")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .is_none()
            {
                return Err(io::Error::other("only completed sessions can be published"));
            }
            let parent = args.get(5).map(|p| id(p)).transpose()?;
            println!("{}", library.publish(item, parent, source)?.revision_id);
        }
        "apply" if args.len() == 6 => {
            library.materialize(item, id(&args[4])?, Path::new(&args[5]))?
        }
        "resolve" if args.len() >= 7 => {
            let chosen = id(&args[4])?;
            let reviewed = args[5..]
                .iter()
                .map(|value| id(value))
                .collect::<io::Result<Vec<_>>>()?;
            println!("{}", library.resolve(item, chosen, &reviewed)?.revision_id);
        }
        _ => return Err(io::Error::other("invalid command arguments")),
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
