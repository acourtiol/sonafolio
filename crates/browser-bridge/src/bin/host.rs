use localscribe_browser_bridge::{
    EXTENSION_ID, Response, origin_allowed, read_frame, transport_connect, write_host_manifest,
};
use std::{
    io::{self, Write},
    path::Path,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--write-manifest") {
        if args.len() != 2 {
            eprintln!("Usage: localscribe-browser-host --write-manifest <new-path>");
            std::process::exit(2);
        }
        let result =
            std::env::current_exe().and_then(|exe| write_host_manifest(&exe, Path::new(&args[1])));
        if let Err(error) = result {
            eprintln!("Could not write native host manifest: {error}");
            std::process::exit(2);
        }
        return;
    }
    if let Err(error) = run(args.first().map(String::as_str)) {
        // Chrome owns stdout framing; diagnostics stay on stderr.
        eprintln!("Native messaging host error: {error}");
    }
}

fn run(origin: Option<&str>) -> io::Result<()> {
    if !origin.is_some_and(|origin| origin_allowed(origin, EXTENSION_ID)) {
        return Ok(());
    }

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    while let Some(bytes) = read_frame(&mut input)? {
        let reply = match transport_connect().and_then(|mut stream| {
            stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
            stream.write_all(&bytes)?;
            stream.flush()?;
            read_frame(&mut stream)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Bridge closed without a response",
                )
            })
        }) {
            Ok(reply) => reply,
            Err(_) => serde_json::to_vec(&Response::new_for_host(false, "app-unavailable"))
                .map_err(io::Error::other)?,
        };
        write_frame_bytes(&mut output, &reply)?;
    }
    Ok(())
}

fn write_frame_bytes(output: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > localscribe_browser_bridge::MAXIMUM_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid reply size",
        ));
    }
    output.write_all(&(bytes.len() as u32).to_le_bytes())?;
    output.write_all(bytes)?;
    output.flush()
}
