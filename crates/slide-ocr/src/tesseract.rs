//! Optional adapter for a user-installed Tesseract 5 executable.

use crate::Languages;
use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const JOB_TIMEOUT: Duration = Duration::from_secs(25);
const STDOUT_LIMIT: usize = 128 * 1024;
const STDERR_LIMIT: usize = 16 * 1024;
const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub(super) struct Tesseract {
    executable: PathBuf,
    languages: Languages,
    data_directory: Option<PathBuf>,
}

pub(super) fn probe(
    executable: Option<&Path>,
    languages: Languages,
    data_candidates: &[Option<PathBuf>],
    cancelled: &AtomicBool,
) -> io::Result<Tesseract> {
    let deadline = Instant::now() + JOB_TIMEOUT;
    check_cancelled(cancelled)?;
    let executable = find_executable(executable)?;
    let version = run_command(
        &executable,
        &[OsString::from("--version")],
        cancelled,
        deadline,
    )?;
    require_v5(&version.stdout)?;

    let candidates: Vec<Option<PathBuf>> = if data_candidates.is_empty() {
        vec![None]
    } else {
        data_candidates.to_vec()
    };
    let requested = languages.tesseract_codes();
    let mut best_missing: Option<Vec<&str>> = None;
    let mut last_error = None;

    for data_directory in candidates {
        check_cancelled(cancelled)?;
        let mut args = vec![OsString::from("--list-langs")];
        append_data_argument(&mut args, data_directory.as_deref());
        match run_command(&executable, &args, cancelled, deadline) {
            Ok(output) => {
                let available = parse_languages(&output.stdout)?;
                let missing = requested
                    .iter()
                    .copied()
                    .filter(|language| !available.contains(*language))
                    .collect::<Vec<_>>();
                if missing.is_empty() {
                    return Ok(Tesseract {
                        executable,
                        languages,
                        data_directory,
                    });
                }
                if best_missing
                    .as_ref()
                    .is_none_or(|current| missing.len() < current.len())
                {
                    best_missing = Some(missing);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(error);
            }
            Err(error) => last_error = Some(error),
        }
    }

    if let Some(missing) = best_missing {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Tesseract is missing requested language{}: {}. Install the matching traineddata files or select a complete local model directory.",
                if missing.len() == 1 { "" } else { "s" },
                missing.join(" + ")
            ),
        ));
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Tesseract has no language-data directory to check.",
        )
    }))
}

impl Tesseract {
    pub(super) fn recognize(&self, image: &Path, cancelled: &AtomicBool) -> io::Result<String> {
        let image = checked_image_path(image)?;
        let deadline = Instant::now() + JOB_TIMEOUT;

        let mut args = vec![
            image.into_os_string(),
            OsString::from("stdout"),
            OsString::from("-l"),
            OsString::from(self.languages.tesseract_codes().join("+")),
            OsString::from("--oem"),
            OsString::from("1"),
            OsString::from("--psm"),
            OsString::from("3"),
        ];
        append_data_argument(&mut args, self.data_directory.as_deref());
        let output = run_command(&self.executable, &args, cancelled, deadline)?;
        normalize_text(&output.stdout)
    }
}

fn find_executable(configured: Option<&Path>) -> io::Result<PathBuf> {
    if let Some(path) = configured {
        if !path.is_absolute() || !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Choose an existing absolute path to the Tesseract 5 executable.",
            ));
        }
        return Ok(path.to_owned());
    }

    let executable_name = if cfg!(windows) {
        "tesseract.exe"
    } else {
        "tesseract"
    };
    let path_value = std::env::var_os("PATH").unwrap_or_default();
    let candidates = std::env::split_paths(&path_value)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(executable_name));
    #[cfg(windows)]
    let candidates = candidates.chain(
        std::env::var_os("ProgramFiles")
            .or_else(|| std::env::var_os("PROGRAMFILES"))
            .map(|program_files| {
                PathBuf::from(program_files)
                    .join("Tesseract-OCR")
                    .join(executable_name)
            }),
    );
    #[cfg(not(windows))]
    let candidates = candidates;
    let mut candidates = candidates;

    candidates
        .find(|path| fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Tesseract 5 is not installed or was not found. Choose its executable, or use Windows OCR.",
            )
        })
}

fn append_data_argument(args: &mut Vec<OsString>, data_directory: Option<&Path>) {
    if let Some(directory) = data_directory {
        args.push(OsString::from("--tessdata-dir"));
        args.push(directory.as_os_str().to_owned());
    }
}

struct ProcessOutput {
    stdout: Vec<u8>,
}

fn run_command(
    executable: &Path,
    args: &[OsString],
    cancelled: &AtomicBool,
    deadline: Instant,
) -> io::Result<ProcessOutput> {
    check_cancelled(cancelled)?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("OMP_THREAD_LIMIT", "2");
    set_conda_tessdata_prefix(&mut command, executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Could not start the selected Tesseract executable: {error}"),
        )
    })?;

    let stdout = child.stdout.take().ok_or_else(|| {
        terminate_child(&mut child);
        io::Error::other("Tesseract stdout pipe was unavailable.")
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        terminate_child(&mut child);
        io::Error::other("Tesseract stderr pipe was unavailable.")
    })?;
    let oversized = Arc::new(AtomicBool::new(false));
    let stdout_thread = read_pipe(stdout, STDOUT_LIMIT, Arc::clone(&oversized));
    let stderr_thread = read_pipe(stderr, STDERR_LIMIT, Arc::clone(&oversized));

    let status = loop {
        if cancelled.load(Ordering::Relaxed) {
            terminate_child(&mut child);
            let _ = join_pipe(stdout_thread);
            let _ = join_pipe(stderr_thread);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Tesseract was cancelled.",
            ));
        }
        if oversized.load(Ordering::Relaxed) {
            terminate_child(&mut child);
            let _ = join_pipe(stdout_thread);
            let _ = join_pipe(stderr_thread);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Tesseract output exceeded its safety limit.",
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                terminate_child(&mut child);
                let _ = join_pipe(stdout_thread);
                let _ = join_pipe(stderr_thread);
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            terminate_child(&mut child);
            let _ = join_pipe(stdout_thread);
            let _ = join_pipe(stderr_thread);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Tesseract exceeded its 25-second job limit.",
            ));
        }
        thread::sleep(POLL_INTERVAL);
    };

    let stdout = join_pipe(stdout_thread)?;
    let stderr = join_pipe(stderr_thread)?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(io::Error::other(if detail.is_empty() {
            format!("Tesseract exited with status {status}.")
        } else {
            format!("Tesseract exited with status {status}: {detail}")
        }));
    }
    Ok(ProcessOutput { stdout })
}

fn read_pipe(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
    oversized: Arc<AtomicBool>,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut output = Vec::with_capacity(limit.min(4096));
        let mut buffer = [0u8; 4096];
        loop {
            let read = pipe.read(&mut buffer)?;
            if read == 0 {
                return Ok(output);
            }
            if output.len() + read > limit {
                oversized.store(true, Ordering::Relaxed);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Tesseract output exceeded its safety limit.",
                ));
            }
            output.extend_from_slice(&buffer[..read]);
        }
    })
}

fn join_pipe(handle: thread::JoinHandle<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    handle
        .join()
        .map_err(|_| io::Error::other("Tesseract output reader stopped unexpectedly."))?
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn set_conda_tessdata_prefix(command: &mut Command, executable: &Path) {
    #[cfg(windows)]
    {
        if std::env::var_os("TESSDATA_PREFIX").is_some() {
            return;
        }
        let bin = executable.parent();
        let is_bin = bin
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"));
        let is_library = bin
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("Library"));
        if is_bin
            && is_library
            && let Some(prefix) = bin.and_then(Path::parent).and_then(Path::parent)
        {
            let data = prefix.join("share").join("tessdata");
            if data.is_dir() {
                command.env("TESSDATA_PREFIX", data);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (command, executable);
}

fn require_v5(stdout: &[u8]) -> io::Result<()> {
    let output = std::str::from_utf8(stdout).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Tesseract returned malformed version text.",
        )
    })?;
    let mut words = output.split_whitespace();
    let program = words.next().unwrap_or_default();
    let version = words.next().unwrap_or_default();
    let major = version.split('.').next().unwrap_or_default();
    if !program.eq_ignore_ascii_case("tesseract") || major != "5" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This option requires Tesseract 5. Check the selected executable version.",
        ));
    }
    Ok(())
}

fn parse_languages(stdout: &[u8]) -> io::Result<HashSet<String>> {
    let output = std::str::from_utf8(stdout).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Tesseract returned malformed language-list text.",
        )
    })?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && line
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .map(str::to_owned)
        .collect())
}

fn checked_image_path(image: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(image).map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The slide image is missing or exceeds the 16 MB OCR limit.",
        )
    })?;
    if !metadata.file_type().is_file() || metadata.len() > IMAGE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The slide image is missing or exceeds the 16 MB OCR limit.",
        ));
    }
    // Keep an ordinary absolute path for Tesseract. Extended Windows paths do
    // not accept the slash that the engine appends to language-data directories.
    std::path::absolute(image)
}

fn normalize_text(stdout: &[u8]) -> io::Result<String> {
    let output = std::str::from_utf8(stdout).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Tesseract returned malformed UTF-8 recognition text.",
        )
    })?;
    if output.chars().any(|character| {
        character.is_control() && !matches!(character, '\n' | '\r' | '\t' | '\u{000c}')
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Tesseract recognition text contained unexpected control characters.",
        ));
    }
    let normalized = output
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\u{000c}', "")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(normalized)
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Tesseract was cancelled.",
        ))
    } else {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{Mutex, atomic::AtomicU64},
    };

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "localscribe tesseract réunion test {} {id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fake_tesseract(directory: &Path, script_body: &str) -> PathBuf {
        let path = directory.join("tesseract mock executable");
        fs::write(&path, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn test_image(directory: &Path) -> PathBuf {
        let image = directory.join("slide image.png");
        fs::write(&image, b"image fixture").unwrap();
        image
    }

    #[test]
    fn probes_requested_languages_and_passes_unicode_paths_as_distinct_arguments() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new();
        let executable = fake_tesseract(
            scratch.path(),
            r#"
printf '<%s>\n' "$@" >> "$0.args"
case "$1" in
  --version) printf 'tesseract 5.5.5\n' ;;
  --list-langs)
    case "$3" in
      *complete*) printf 'List of available languages (2):\nfra\neng\n' ;;
      *) printf 'List of available languages (1):\neng\n' ;;
    esac ;;
  *) printf '  Échéance confirmée  \r\n\r\n Décision approuvée \f\n' ;;
esac
"#,
        );
        let incomplete = scratch.path().join("models missing");
        let complete = scratch.path().join("models complete with spaces");
        fs::create_dir_all(&incomplete).unwrap();
        fs::create_dir_all(&complete).unwrap();
        let candidates = [Some(incomplete), Some(complete.clone())];
        let cancelled = AtomicBool::new(false);

        let tesseract = probe(
            Some(&executable),
            Languages::FrenchAndEnglish,
            &candidates,
            &cancelled,
        )
        .unwrap();
        assert_eq!(
            tesseract.data_directory.as_deref(),
            Some(complete.as_path())
        );
        assert_eq!(
            tesseract
                .recognize(&test_image(scratch.path()), &cancelled)
                .unwrap(),
            "Échéance confirmée\nDécision approuvée"
        );

        let arguments_path = PathBuf::from(format!("{}.args", executable.display()));
        let arguments = fs::read_to_string(arguments_path).unwrap();
        assert!(arguments.contains("<-l>\n<fra+eng>"));
        assert!(arguments.contains("<--oem>\n<1>\n<--psm>\n<3>"));
        assert!(arguments.contains("<--tessdata-dir>\n<"));
        assert!(arguments.contains("slide image.png"));
    }

    #[test]
    fn cancellation_kills_a_running_ocr_process_promptly() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new();
        let executable = fake_tesseract(
            scratch.path(),
            r#"
case "$1" in
  --version) printf 'tesseract 5.5.5\n' ;;
  --list-langs) printf 'fra\n' ;;
  *) exec sleep 5 ;;
esac
"#,
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        let tesseract = probe(Some(&executable), Languages::French, &[None], &cancelled).unwrap();
        let image = test_image(scratch.path());
        let thread_cancel = Arc::clone(&cancelled);
        let worker = thread::spawn(move || tesseract.recognize(&image, &thread_cancel));
        thread::sleep(Duration::from_millis(100));
        cancelled.store(true, Ordering::Relaxed);
        let started = Instant::now();
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn rejects_wrong_versions() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new();
        let executable = fake_tesseract(
            scratch.path(),
            r#"
case "$1" in
  --version) printf 'tesseract 4.1.1\n' ;;
  *) printf 'recognition text' ;;
esac
"#,
        );
        let cancelled = AtomicBool::new(false);
        let error = probe(Some(&executable), Languages::English, &[None], &cancelled).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn rejects_non_utf8_ocr_text() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new();
        let executable = fake_tesseract(
            scratch.path(),
            r#"
case "$1" in
  --version) printf 'tesseract 5.5.5\n' ;;
  --list-langs) printf 'eng\n' ;;
  *) printf '\377' ;;
esac
"#,
        );
        let cancelled = AtomicBool::new(false);
        let tesseract = probe(Some(&executable), Languages::English, &[None], &cancelled).unwrap();
        let image = test_image(scratch.path());
        let error = tesseract.recognize(&image, &cancelled).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn kills_a_child_that_exceeds_the_stdout_limit() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scratch = Scratch::new();
        let executable = fake_tesseract(
            scratch.path(),
            r#"
case "$1" in
  --version) printf 'tesseract 5.5.5\n' ;;
  --list-langs) printf 'eng\n' ;;
  *) i=0; while [ "$i" -lt 20000 ]; do printf '1234567890'; i=$((i + 1)); done ;;
esac
"#,
        );
        let cancelled = AtomicBool::new(false);
        let tesseract = probe(Some(&executable), Languages::English, &[None], &cancelled).unwrap();
        let image = test_image(scratch.path());
        let started = Instant::now();
        let error = tesseract.recognize(&image, &cancelled).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
