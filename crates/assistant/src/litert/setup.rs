//! Opt-in accelerator installation. Extract only verified downloads into a fresh
//! directory. The private interpreter never imports packages from the user.
use super::*;
use sonafolio_speech::stage_pinned;
use std::{
    fs, io,
    process::{Command, Stdio},
    sync::atomic::AtomicU64,
};

#[derive(Deserialize)]
struct Artifact<'a> {
    file: &'a str,
    url: &'a str,
    size: u64,
    sha256: &'a str,
    offset: Option<u64>,
}

fn artifacts(name: &str, os: &str) -> Vec<Artifact<'static>> {
    let mut groups: std::collections::HashMap<&str, Vec<Artifact<'static>>> =
        serde_json::from_str(include_str!("../../../../build/LiteRTArtifacts.json"))
            .expect("built-in LiteRT artifacts");
    let keys: &[&str] = match (name, os) {
        ("apple", "macos") => &["apple"],
        ("nvidia", "windows") => &["windows", "windows-nvidia"],
        ("nvidia", "linux") => &["linux", "linux-nvidia"],
        ("intel-ptl" | "intel-ptl-12b" | "intel-lnl-12b" | "intel-lnl", "windows") => {
            &["windows", "intel"]
        }
        ("qualcomm", "windows") => &["qualcomm"],
        _ => &[],
    };
    keys.iter()
        .flat_map(|key| groups.remove(key).expect("known artifact group"))
        .collect()
}

fn host_profile(name: &str) -> Option<Profile<'static>> {
    profile(
        name,
        &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    )
}

pub fn bytes(name: &str) -> u64 {
    host_profile(name).map_or(0, |p| {
        if let Some(m) = amd::model(name) {
            return m.bytes();
        }
        p.size
            + artifacts(name, std::env::consts::OS)
                .iter()
                .map(|a| a.size)
                .sum::<u64>()
    })
}

pub(super) fn interpreter(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) {
        "python/python.exe"
    } else {
        "python/bin/python3"
    })
}

pub fn install(
    name: &str,
    root: &Path,
    cancel: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<PathBuf> {
    let p = host_profile(name)
        .ok_or_else(|| io::Error::other("Unsupported accelerator on this device."))?;
    if !root.is_absolute() {
        return Err(io::Error::other("Choose an absolute runtime directory."));
    }
    let folder = root.join("litert");
    fs::create_dir_all(&folder)?;
    let dest = folder.join(name);
    if dest.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "The accelerator is already installed.",
        ));
    }
    let tmp = tempfile::tempdir_in(&folder)?;
    let dir = tmp.path();
    if let Some(m) = amd::model(name) {
        m.install(dir, cancel, received)?;
        measure_tasks(
            dir,
            &dir.join("models").join(p.repository).join(p.file),
            p.backend,
            cancel,
        )?;
    } else {
        prepare_litert(name, dir, &p, cancel, received)?;
    }
    fs::write(dir.join("qualified"), p.sha256)?;
    let mut marker = tempfile::NamedTempFile::new_in(&folder)?;
    std::io::Write::write_all(&mut marker, name.as_bytes())?;
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    fs::rename(dir, &dest)?;
    if let Err(error) = marker.persist(folder.join("active")) {
        let _ = fs::rename(&dest, dir);
        return Err(error.error);
    }
    UNAVAILABLE.store(false, Ordering::Relaxed);
    Ok(dest)
}

fn prepare_litert(
    name: &str,
    dir: &Path,
    p: &Profile<'static>,
    cancel: &AtomicBool,
    received: &AtomicU64,
) -> io::Result<()> {
    let progress = |base| move |n| received.store(base + n, Ordering::Relaxed);
    let packages = artifacts(name, std::env::consts::OS);
    let mut base = 0;
    for package in &packages {
        stage_pinned(
            package.url,
            package.size,
            package.sha256,
            &dir.join(package.file),
            cancel,
            progress(base),
            package.offset,
        )?;
        base += package.size;
    }
    let python = interpreter(dir);
    #[cfg(windows)]
    let tar = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Missing Windows folder"))?,
    )
    .join("System32/tar.exe");
    #[cfg(not(windows))]
    let tar = "/usr/bin/tar";
    let mut unpack = Command::new(tar);
    crate::inference::prepare_command(&mut unpack);
    let status = unpack
        .args(["-xzf", "python.tar.gz"])
        .env_remove("TAR_OPTIONS")
        .env_remove("GZIP")
        .current_dir(dir)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Could not unpack the local interpreter."));
    }
    let mut prepare = Command::new(&python);
    crate::inference::prepare_command(&mut prepare);
    let status = prepare
        .args(["-I", "-c", include_str!("setup.py")])
        .current_dir(dir)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Could not prepare the accelerator."));
    }
    for artifact in packages {
        fs::remove_file(dir.join(artifact.file))?;
    }
    let model = dir.join("gemma.litertlm");
    stage_pinned(
        &format!(
            "https://huggingface.co/litert-community/{}/resolve/{}/{}",
            p.repository, p.revision, p.file
        ),
        p.size,
        p.sha256,
        &model,
        cancel,
        progress(base),
        None,
    )?;

    let sample = dir.join("sample");
    fs::write(
        &sample,
        "Return just the final month in English. We proposed June but confirmed July.",
    )?;
    let answer = dir.join("answer");
    let mut command = Command::new(&python);
    command
        .args(["-I", "-c", include_str!("../litert.py")])
        .arg(&model)
        .arg(sample)
        .arg(crate::writing::SYSTEM)
        .arg(&answer)
        .arg(
            capacity(p.backend)
                .ok_or_else(|| io::Error::other("Unknown accelerator."))?
                .to_string(),
        )
        .args(["32", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::inference::prepare_command(&mut command);
    let mut child = command.spawn()?;
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(900) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                if cancel.load(Ordering::Acquire) {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::TimedOut
                },
                "Accelerator setup stopped.",
            ));
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() || !fs::read_to_string(&answer)?.to_lowercase().contains("july") {
                return Err(io::Error::other(
                    "The accelerator did not pass the local test.",
                ));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    fs::remove_file(dir.join("sample"))?;
    fs::remove_file(answer)?;
    measure_tasks(dir, &model, p.backend, cancel)
}

pub(super) fn measure_tasks(
    dir: &Path,
    model: &Path,
    backend: &'static str,
    cancel: &AtomicBool,
) -> io::Result<()> {
    // Use the same synthetic tasks as llama.cpp. Exclude first-run compilation.
    let exe = if backend.starts_with("fastflowlm-") {
        amd::executable(dir)
    } else {
        interpreter(dir)
    };
    let mut runtime = SummaryRuntime::new(exe).expecting_backend(backend);
    runtime.attempt_timeout = Duration::from_secs(90);
    runtime.job_timeout = runtime.attempt_timeout;
    let mut timings = Vec::new();
    for task in crate::calibration::Task::GENERATION {
        let measurement = crate::calibration::measure(&runtime, model, task, cancel);
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Ok(value) = measurement {
            timings.push(value);
        }
    }
    if timings.is_empty() {
        return Err(io::Error::other("Gemma failed both meeting tests."));
    }
    if !full_task_backend(backend)
        && !timings.iter().any(|m| {
            Duration::from_millis(m.inference_ms.saturating_add(m.load_ms.unwrap_or(0)))
                <= LIVE_LIMIT
        })
    {
        return Err(io::Error::other(
            "Gemma was too slow for live requests on this computer.",
        ));
    }
    fs::write(dir.join("timings.json"), serde_json::to_vec(&timings)?)?;
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "downloads and compiles the official Core AI model"]
fn install_apple_runtime() {
    let dir = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_INSTALL").unwrap());
    install("apple", &dir, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap();
    assert!(installed(&dir).is_some());
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
#[test]
#[ignore = "downloads the selected Gemma model and requires a ready AMD XDNA2 NPU"]
fn install_amd_assistant() {
    let dir = PathBuf::from(std::env::var_os("SONAFOLIO_TEST_INSTALL").unwrap());
    let name = std::env::var("SONAFOLIO_TEST_AMD_MODEL").unwrap_or_else(|_| "amd-e2b".into());
    let m = amd::model(&name).unwrap();
    let received = AtomicU64::new(0);
    let path = install(&name, &dir, &AtomicBool::new(false), &received).unwrap();
    assert_eq!(received.load(Ordering::Relaxed), m.bytes());
    let a = installed(&dir).unwrap();
    assert_eq!(
        a.model,
        path.join("models").join(m.repository).join("model.q4nx")
    );
    let data: Vec<crate::calibration::Measurement> =
        serde_json::from_slice(&fs::read(path.join("timings.json")).unwrap()).unwrap();
    println!("{data:?}");
    for task in crate::calibration::Task::GENERATION {
        assert!(
            data.iter()
                .any(|m| m.task == task && Some(m.backend.as_str()) == a.runtime.expected_backend)
        );
    }
    assert_eq!(full_assistant(&dir).is_some(), name == "amd-12b");
}

#[test]
fn profiles_have_complete_pinned_installers() {
    for (name, os) in [
        ("apple", "macos"),
        ("nvidia", "windows"),
        ("nvidia", "linux"),
        ("intel-lnl", "windows"),
        ("intel-ptl", "windows"),
        ("intel-ptl-12b", "windows"),
        ("intel-lnl-12b", "windows"),
        ("qualcomm", "windows"),
    ] {
        let packages = artifacts(name, os);
        let mut files = std::collections::BTreeSet::new();
        for a in packages {
            assert!(a.size > 0 && a.url.starts_with("https://"));
            assert_eq!(hex::decode(a.sha256).unwrap().len(), 32);
            assert_eq!(Path::new(a.file).file_name().unwrap(), a.file);
            assert!(files.insert(a.file));
            assert_eq!(a.offset.is_some(), a.file.ends_with(".deflate"));
        }
        assert!(files.contains("litert-lm-api-nightly.whl") && files.contains("python.tar.gz"));
        if name == "qualcomm" {
            for arch in [73, 81] {
                assert!(files.contains(format!("libqnnhtpv{arch}.cat.deflate").as_str()));
                assert!(files.contains(format!("libQnnHtpV{arch}Skel.so.deflate").as_str()));
            }
        }
    }
}
