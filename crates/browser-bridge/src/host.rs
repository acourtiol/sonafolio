use crate::{
    Response, companion_origin_allowed, read_frame, transport_connect, write_host_manifest,
};
use std::{
    io::{self, Write},
    path::Path,
};

/// Persist the AppImage path, never the temporary FUSE mount or extracted binary.
pub fn desktop_executable() -> io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    if let (Some(dir), Some(image)) = (std::env::var_os("APPDIR"), std::env::var_os("APPIMAGE")) {
        let image = std::path::PathBuf::from(image);
        if image.is_absolute()
            && image.is_file()
            && Path::new(&dir)
                .join("usr/bin/sonafolio-desktop")
                .canonicalize()
                .as_ref()
                .ok()
                == Some(&exe)
        {
            return Ok(image);
        }
    }
    Ok(exe)
}

/// Run before initializing the GUI, logging, or desktop updater.
pub fn dispatch() -> bool {
    let Some(first) = std::env::args_os().nth(1) else {
        return false;
    };
    if first != "--write-manifest" && !first.to_string_lossy().starts_with("chrome-extension://") {
        return false;
    }
    host_main();
    true
}

fn host_main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--write-manifest") {
        if args.len() != 2 {
            eprintln!("Usage: sonafolio-desktop --write-manifest <new-path>");
            std::process::exit(2);
        }
        let result =
            desktop_executable().and_then(|exe| write_host_manifest(&exe, Path::new(&args[1])));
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
    if !origin.is_some_and(companion_origin_allowed) {
        return Ok(());
    }

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut launched = false;
    while let Some(bytes) = read_frame(&mut input)? {
        let reply = if let Ok(request) = serde_json::from_slice::<crate::companion::Request>(&bytes)
        {
            companion(origin.unwrap_or_default(), request, &mut launched)?
        } else {
            capture(&bytes)?
        };
        write_frame_bytes(&mut output, &reply)?;
    }
    Ok(())
}

fn capture(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let unavailable = |stage: &'static str| {
        // Keep the existing status for older extensions. Expose the stage
        // without including private packet contents, socket paths or OS errors.
        serde_json::to_vec(&serde_json::json!({
            "ok": false,
            "status": "app-unavailable",
            "bridgeFailure": stage,
        }))
        .map_err(io::Error::other)
    };
    let Ok(mut stream) = transport_connect() else {
        return unavailable("connect");
    };
    if stream
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .and_then(|()| stream.write_all(bytes))
        .and_then(|()| stream.flush())
        .is_err()
    {
        return unavailable("send");
    }
    match read_frame(&mut stream) {
        Ok(Some(reply)) => Ok(reply),
        Ok(None) | Err(_) => unavailable("reply"),
    }
}

fn write_frame_bytes(output: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > crate::MAXIMUM_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid reply size",
        ));
    }
    output.write_all(&(bytes.len() as u32).to_le_bytes())?;
    output.write_all(bytes)?;
    output.flush()
}

fn companion(
    origin: &str,
    request: crate::companion::Request,
    launched: &mut bool,
) -> io::Result<Vec<u8>> {
    use crate::{
        companion::{Command, ENDPOINT, Envelope},
        desktop_ipc,
    };
    if !request.valid() {
        return serde_json::to_vec(&Response::new_for_host(false, "unsupported-page"))
            .map_err(io::Error::other);
    }
    let hello = matches!(request.command, Command::Hello);
    let bytes = serde_json::to_vec(&Envelope {
        origin: origin.to_owned(),
        request,
    })
    .map_err(io::Error::other)?;
    match desktop_ipc::exchange(ENDPOINT, &bytes) {
        Ok(reply) => Ok(reply),
        Err(error) => {
            if hello
                && !*launched
                && matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                )
            {
                *launched = true;
                let desktop = desktop_executable()?.canonicalize()?;
                if desktop.is_file() {
                    let child = std::process::Command::new(desktop)
                        .arg("--chrome-companion")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    if let Ok(mut child) = child {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                }
            }
            serde_json::to_vec(&Response::new_for_host(false, "app-unavailable"))
                .map_err(io::Error::other)
        }
    }
}
