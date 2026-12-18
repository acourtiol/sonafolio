use sonafolio_assistant::{SummaryRuntime, calibration};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn failure(message: &str) -> io::Error {
    io::Error::other(message)
}

pub(super) fn verify(
    id: &str,
    path: &Path,
    model: Option<&(std::path::PathBuf, &'static str)>,
    legacy_root: Option<&Path>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    #[cfg(not(all(any(windows, target_os = "linux"), target_arch = "x86_64")))]
    let _ = legacy_root;
    match id {
        "speakers" => {
            let root = path
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| failure("Missing speaker runtime directory"))?;
            #[cfg(target_os = "macos")]
            for name in ["libsherpa-onnx-c-api.dylib", "libonnxruntime.dylib"] {
                sonafolio_app_updates::runtimes::verify_macos_code(&root.join("lib").join(name))?;
            }
            let helper = sonafolio_speakers::managed_helper_path(root);
            #[cfg(target_os = "macos")]
            sonafolio_app_updates::runtimes::verify_macos_code(&helper)?;
            let fixtures = tempfile::tempdir()?;
            let fixture = fixtures.path().join("speaker-health.flac");
            fs::write(
                &fixture,
                include_bytes!("../../../../assets/sample/pilot.flac"),
            )?;
            run(
                Command::new(&helper).arg("--probe").arg(root).arg(&fixture),
                cancel,
            )?;
            for workload in [
                sonafolio_speakers::Workload::Voice,
                sonafolio_speakers::Workload::Diarization,
            ] {
                sonafolio_speakers::qualify_backend(&helper, root, &fixture, workload, cancel)?;
            }
        }
        "speech-openvino" => {
            use sonafolio_speech::OpenVinoDevice::{Gpu, Npu};
            let probe = sonafolio_speech::openvino::probe(path)?;
            let devices: Vec<_> = [Npu, Gpu]
                .into_iter()
                .filter(|device| {
                    probe
                        .devices
                        .iter()
                        .any(|reported| reported == device.argument())
                })
                .collect();
            if devices.is_empty() {
                return Err(failure(
                    "Intel OpenVINO reported no usable GPU or NPU on this device",
                ));
            }
            // The runtime and model exports are separate downloads. Device calibration
            // qualifies the selected model once its export is available locally.
            if let Some(model) = local_whisper_candidates()?
                .into_iter()
                .find(|model| sonafolio_speech::openvino::model_is_installed(&model.path))
            {
                sonafolio_speech::verify_speech_model(&model, cancel)?;
                sonafolio_speech::openvino::verify_local_model(&model.path, cancel)?;
                let sample = crate::model_guide::calibration::bundled_pilot_sample(cancel)?;
                let mut passed = Vec::new();
                for device in devices {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(io::Error::from(io::ErrorKind::Interrupted));
                    }
                    let config = sonafolio_speech::Configuration {
                        executable: path.to_owned(),
                        model: model.path.clone(),
                        language: Some("en".into()),
                        prompt: None,
                        runtime: sonafolio_speech::Runtime::WhisperOpenVino { device },
                        fallbacks: Vec::new(),
                        timeout: Duration::from_secs(60),
                    };
                    let result = sonafolio_speech::Transcriber::new(&config)
                        .transcribe_wav_bytes(sample.full_wav_bytes().to_vec(), cancel);
                    if cancel.load(Ordering::Relaxed) {
                        return Err(io::Error::from(io::ErrorKind::Interrupted));
                    }
                    match result {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                            return Err(error);
                        }
                        Ok(transcript)
                            if transcript.backend == device.backend()
                                && transcript.segments.iter().any(|segment| {
                                    segment.text.chars().any(char::is_alphanumeric)
                                }) =>
                        {
                            passed.push(device.argument().to_owned());
                        }
                        _ => {}
                    }
                }
                if passed.is_empty() {
                    return Err(failure(
                        "OpenVINO did not transcribe the health sample on any reported device.",
                    ));
                }
                let folder = path
                    .parent()
                    .ok_or_else(|| failure("The OpenVINO launcher has no runtime directory."))?;
                let mut temporary = tempfile::NamedTempFile::new_in(folder)?;
                let qualification =
                    sonafolio_speech::openvino::QualifiedDevices::from_probe(probe, passed);
                serde_json::to_writer(&mut temporary, &qualification).map_err(io::Error::other)?;
                temporary.as_file().sync_all()?;
                temporary
                    .persist(folder.join("sonafolio-qualified-devices.json"))
                    .map_err(|error| error.error)?;
            }
        }
        "speech-cpu" | "speech-metal" | "speech-coreml" | "speech-opencl" | "speech-hexagon" => {
            use sonafolio_speech::Runtime;
            #[cfg(target_os = "macos")]
            sonafolio_app_updates::runtimes::verify_macos_code(path)?;
            let (model, runtime, backend) = match id {
                "speech-coreml" => {
                    let model = local_whisper_candidates()?
                        .into_iter()
                        .find(|model| sonafolio_speech::has_coreml_encoder(&model.path))
                        .ok_or_else(|| {
                            failure("Install a matching Core ML encoder to qualify this runtime.")
                        })?;
                    sonafolio_speech::verify_speech_model(&model, cancel)?;
                    (model.path, Runtime::WhisperCppCoreMl, "coreml")
                }
                id => {
                    let model = local_whisper_model(cancel)?.ok_or_else(|| {
                        failure("Install a Whisper model to qualify this runtime.")
                    })?;
                    let cpu_only = id == "speech-cpu";
                    (
                        model,
                        Runtime::WhisperCpp { cpu_only },
                        id.strip_prefix("speech-").unwrap(),
                    )
                }
            };
            let sample = crate::model_guide::calibration::bundled_pilot_sample(cancel)?;
            let config = sonafolio_speech::Configuration {
                executable: path.to_owned(),
                model,
                language: Some("en".into()),
                prompt: None,
                runtime,
                fallbacks: Vec::new(),
                timeout: Duration::from_secs(60),
            };
            let transcript = sonafolio_speech::Transcriber::new(&config)
                .transcribe_wav_bytes(sample.full_wav_bytes().to_vec(), cancel)?;
            if transcript.backend != backend
                || !transcript
                    .segments
                    .iter()
                    .any(|segment| segment.text.chars().any(char::is_alphanumeric))
            {
                return Err(failure(
                    "Whisper did not transcribe the health sample on the expected backend.",
                ));
            }
        }
        #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
        component
            if component == "speech-vulkan"
                || component.starts_with("speech-rocm-")
                || (cfg!(target_os = "linux") && component == "speech-cuda") =>
        {
            let backend = match component {
                "speech-vulkan" => "vulkan",
                "speech-cuda" => "cuda",
                _ => "rocm",
            };
            let model = local_whisper_model(cancel)?
                .ok_or_else(|| failure("Install a Whisper model to qualify the GPU runtime."))?;
            let sample = crate::model_guide::calibration::bundled_pilot_sample(cancel)?;
            let config = sonafolio_speech::Configuration {
                executable: path.to_owned(),
                model,
                language: Some("en".into()),
                prompt: None,
                runtime: sonafolio_speech::Runtime::WhisperCpp { cpu_only: false },
                fallbacks: Vec::new(),
                timeout: Duration::from_secs(60),
            };
            let transcript = sonafolio_speech::Transcriber::new(&config)
                .transcribe_wav_bytes(sample.full_wav_bytes().to_vec(), cancel)?;
            if transcript.backend != backend
                || !transcript
                    .segments
                    .iter()
                    .any(|segment| segment.text.chars().any(char::is_alphanumeric))
            {
                return Err(failure(
                    "The publisher Whisper engine could not transcribe the sample on the selected GPU.",
                ));
            }
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        "speech-cuda" => {
            let model = local_whisper_model(cancel)?.ok_or_else(|| {
                failure("No compatible local Whisper model is available to qualify CUDA")
            })?;
            let sample_dir = tempfile::tempdir()?;
            let sample_path = sample_dir.path().join("runtime-health.wav");
            let sample = crate::model_guide::calibration::bundled_pilot_sample(cancel)?;
            fs::write(&sample_path, sample.full_wav_bytes())?;
            let transcript = sample_dir.path().join("transcript");
            let inference = run(
                Command::new(path)
                    .arg("-m")
                    .arg(model)
                    .arg("-f")
                    .arg(sample_path)
                    // Keep engine diagnostics enabled so a CPU fallback is distinguishable.
                    .args(["-nt", "-otxt", "-of"])
                    .arg(&transcript),
                cancel,
            )?;
            verify_cuda_inference(
                &inference,
                &fs::read_to_string(transcript.with_extension("txt"))?,
            )?;
        }
        #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
        "speech-fastflowlm" => {
            let root = legacy_root.ok_or_else(|| failure("Missing AMD NPU model location"))?;
            sonafolio_speech::managed_runtime::fastflowlm::qualify_updated_runtime(
                path, root, cancel,
            )?;
        }
        "media-ffmpeg" => {
            let ffprobe = path.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
            run(Command::new(ffprobe).arg("-version"), cancel)?;
            run(
                Command::new(path).args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=16000:cl=mono",
                    "-t",
                    "0.1",
                    "-f",
                    "null",
                    "-",
                ]),
                cancel,
            )?;
        }
        component if component.starts_with("assistant-") => {
            let help = run(Command::new(path).arg("--help"), cancel)?;
            for flag in [
                "--api-key-file",
                "--offline",
                "--parallel",
                "--cors-origins",
                "--cors-methods",
                "--reasoning",
            ] {
                if !help.contains(flag) {
                    return Err(failure(&format!(
                        "This llama-server does not support {flag}"
                    )));
                }
            }
            if component != "assistant-cpu" {
                let devices = run(Command::new(path).arg("--list-devices"), cancel)?.to_lowercase();
                let backend = match component {
                    "assistant-metal" => "metal",
                    "assistant-vulkan" => "vulkan",
                    "assistant-opencl" => "opencl",
                    "assistant-hexagon" => "hexagon",
                    "assistant-cuda" => "cuda",
                    id if id == "assistant-rocm" || id.starts_with("assistant-rocm-") => "rocm",
                    _ => return Err(failure("Unknown assistant backend")),
                };
                if !has_backend(&devices, backend) {
                    return Err(failure("The updated assistant cannot use the selected GPU"));
                }
            }
            if component == "assistant-hexagon" && model.is_none() {
                return Err(failure(
                    "Install a local assistant model to qualify Hexagon.",
                ));
            }
            if component == "assistant-opencl" && model.is_none() {
                return Err(failure(
                    "Install a local assistant model to qualify Adreno.",
                ));
            }
            if component.starts_with("assistant-rocm-") && model.is_none() {
                return Err(failure(
                    "Install a local assistant model to qualify the ROCm runtime.",
                ));
            }
            if let Some((model, expected_hash)) = model {
                let mut runtime = SummaryRuntime::new(path);
                if component == "assistant-hexagon" {
                    runtime = runtime.expecting_backend("hexagon");
                }
                runtime.gpu_layers = (component == "assistant-cpu").then_some(0);
                runtime.attempt_timeout = Duration::from_secs(90);
                runtime.job_timeout = Duration::from_secs(180);
                calibration::verify_model(&runtime, model, expected_hash, cancel)
                    .map_err(io::Error::other)?;
                let measured =
                    calibration::measure(&runtime, model, calibration::Task::Question, cancel)
                        .map_err(io::Error::other)?;
                if component == "assistant-hexagon" && measured.backend != "hexagon" {
                    return Err(failure("The assistant test did not use Hexagon."));
                }
                if component == "assistant-opencl" && measured.backend != "opencl" {
                    return Err(failure("The assistant test did not use OpenCL."));
                }
                if component.starts_with("assistant-rocm") && measured.backend != "rocm" {
                    return Err(failure(
                        "The assistant test did not use the requested ROCm GPU.",
                    ));
                }
            }
        }
        _ => return Err(failure("Unknown runtime health check")),
    }
    Ok(())
}

fn run(command: &mut Command, cancel: &AtomicBool) -> io::Result<String> {
    let dir = tempfile::tempdir()?;
    let log_path = dir.path().join("probe.log");
    let log = fs::File::create_new(&log_path)?;
    let stderr = log.try_clone()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(stderr));
    if let Some(parent) = Path::new(command.get_program())
        .parent()
        .map(Path::to_path_buf)
    {
        command.current_dir(parent);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(45);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.load(Ordering::Acquire)
            || Instant::now() >= deadline
            || log.metadata()?.len() > 2 * 1024 * 1024
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failure("Runtime test interrupted or timed out"));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        return Err(failure(&format!("Runtime test exited with {status}")));
    }
    // Reopen for reading: the inherited writers were opened write-only.
    let mut text = Vec::new();
    fs::File::open(log_path)?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

fn has_backend(output: &str, backend: &str) -> bool {
    let prefixes: &[&str] = match backend {
        "metal" => &["mtl", "metal"],
        "rocm" => &["rocm", "hip"],
        "vulkan" => &["vulkan"],
        "opencl" => &["opencl", "gpuopencl"],
        "hexagon" => &["htp"],
        "cuda" => &["cuda"],
        _ => return false,
    };
    output
        .lines()
        .filter_map(|line| line.trim().split_once(':'))
        .any(|(id, details)| {
            if cfg!(target_os = "linux") && backend == "vulkan" {
                let details = details.to_ascii_lowercase();
                if details.contains("llvmpipe") || details.contains("lavapipe") {
                    return false;
                }
            }
            let id = id.to_ascii_lowercase();
            if backend == "opencl" && prefixes.contains(&id.as_str()) {
                return true;
            }
            prefixes.iter().any(|prefix| {
                id.strip_prefix(prefix).is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit())
                })
            })
        })
}

#[cfg(test)]
fn valid_whisper_cli_help(help: &str) -> bool {
    help.contains("whisper-cli") && help.contains("-m") && help.contains("-f")
}

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
fn verify_cuda_inference(output: &str, transcript: &str) -> io::Result<()> {
    let active = output.lines().any(|line| {
        let Some((_, diagnostic)) = line.rsplit_once(':') else {
            return false;
        };
        let diagnostic = diagnostic.trim().to_ascii_lowercase();
        diagnostic
            .strip_prefix("using cuda")
            .and_then(|device| device.strip_suffix(" backend"))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
    });
    if !active || !transcript.chars().any(char::is_alphanumeric) {
        return Err(failure(
            "The updated engine could not transcribe the sample with CUDA; keeping the current runtime",
        ));
    }
    Ok(())
}

pub(super) fn local_whisper_candidates()
-> io::Result<Vec<sonafolio_speech::catalog::ModelCandidate>> {
    let preferences = crate::preferences::Preferences::load()?;
    let mut directories = Vec::new();
    if let Some(model) = preferences.speech.model.as_deref()
        && let Some(directory) = model.parent()
    {
        directories.push(directory.to_path_buf());
    }
    if let Some(directory) = preferences.speech_models_dir {
        directories.push(directory);
    }
    if let Some(directory) = crate::model_guide::default_models() {
        directories.push(directory);
    }
    let mut candidates: Vec<_> = directories
        .iter()
        .flat_map(|directory| sonafolio_speech::catalog::installed_models(directory, false))
        .filter(|model| model.path.extension().is_some_and(|ext| ext == "bin"))
        .collect();
    candidates.sort_by(|left, right| {
        (left.file_bytes(), &left.path).cmp(&(right.file_bytes(), &right.path))
    });
    candidates.dedup_by(|left, right| left.path == right.path);
    Ok(candidates)
}

fn local_whisper_model(cancel: &AtomicBool) -> io::Result<Option<std::path::PathBuf>> {
    for model in local_whisper_candidates()? {
        match sonafolio_speech::verify_speech_model(&model, cancel) {
            Ok(()) => return Ok(Some(model.path)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "downloads the signed Metal assistant and runs a local model"]
    fn online_metal_assistant_upgrade() {
        use sonafolio_app_updates::runtimes::{GithubRuntimeProvider, RuntimePlatform};
        let cancel = super::AtomicBool::new(false);
        let root = tempfile::tempdir().unwrap();
        let models = crate::preferences::preference_file()
            .unwrap()
            .parent()
            .unwrap()
            .join("Models");
        let model = sonafolio_speech::catalog::AssistantModel::ALL
            .into_iter()
            .filter(|model| model.path(&models).is_file())
            .min_by_key(|model| model.bytes())
            .unwrap();
        let update = GithubRuntimeProvider
            .discover(
                RuntimePlatform::MacosAarch64,
                "assistant-metal",
                None,
                &cancel,
            )
            .unwrap()
            .unwrap();
        GithubRuntimeProvider
            .install(root.path(), &update, &cancel, |path| {
                super::verify(
                    "assistant-metal",
                    path,
                    Some(&(model.path(&models), model.sha256())),
                    None,
                    &cancel,
                )
            })
            .unwrap();
    }

    #[test]
    #[ignore = "downloads the published Sherpa-ONNX pack into a temporary directory"]
    fn online_speaker_upgrade() {
        use sonafolio_app_updates::{
            components,
            runtimes::{self, RuntimePlatform},
        };
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let root = tempfile::tempdir().unwrap();
        let platform = RuntimePlatform::current().unwrap();
        let component = components::discover(platform, "speakers", Some(4_000_010), &cancel)
            .unwrap()
            .unwrap();
        component
            .install(root.path(), &cancel, |entry| {
                super::verify("speakers", entry, None, None, &cancel)
            })
            .unwrap();
        assert_eq!(
            runtimes::active_version(root.path(), "speakers")
                .unwrap()
                .unwrap()
                .0,
            component.revision()
        );
        assert!(
            components::discover(platform, "speakers", Some(component.revision()), &cancel)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn publisher_device_aliases_require_an_enumerated_adapter() {
        for (backend, line) in [
            ("metal", "  MTL0: Apple M4"),
            ("rocm", "ROCm0: Radeon"),
            ("vulkan", " Vulkan0: Radeon"),
            ("opencl", " OpenCL: Qualcomm Adreno"),
            ("hexagon", " HTP0: Snapdragon"),
        ] {
            assert!(super::has_backend(line, backend));
        }
        assert!(!super::has_backend(
            "ggml_vulkan: no devices found",
            "vulkan"
        ));
        assert!(!super::has_backend("CUDA error: driver missing", "cuda"));
    }

    #[test]
    fn speech_cuda_health_requires_a_real_cuda_inference() {
        let valid_help = "usage: whisper-cli [options] file0\n  -m FNAME model\n  -f FNAME audio\n";
        assert!(super::valid_whisper_cli_help(valid_help));
        assert!(!super::valid_whisper_cli_help("usage: whisper-cli"));
        let diagnostic = "whisper_backend_init_gpu: using CUDA0 backend\r\n";
        assert!(super::verify_cuda_inference(diagnostic, "hello").is_ok());
        assert!(super::verify_cuda_inference(diagnostic, "\n").is_err());
        assert!(super::verify_cuda_inference("whisper: using CPU backend", "hello").is_err());
        assert!(super::verify_cuda_inference("whisper: not using CUDA0 backend", "hello").is_err());
        assert!(super::verify_cuda_inference("transcription succeeded", "hello").is_err());
    }
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
#[test]
#[ignore = "requires a Windows NVIDIA device and completed local CUDA/model setup"]
fn native_installed_cuda_transcription() {
    use sonafolio_speech::managed_runtime::{self, Compute};
    let path = super::active_path("speech-cuda")
        .or_else(|| {
            let root = crate::speech_engines::runtime_root()?;
            let asset = managed_runtime::available()
                .iter()
                .find(|asset| asset.backend == Compute::Cuda)?;
            managed_runtime::installed_executable(&root, asset)
        })
        .expect("Run recommended CUDA setup and download a local Whisper model first");
    verify("speech-cuda", &path, None, None, &AtomicBool::new(false)).unwrap();
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
#[test]
#[ignore = "downloads the official Vulkan runtime and runs it against the local device"]
fn native_upstream_vulkan_activation() {
    use sonafolio_app_updates::runtimes::{self, GithubRuntimeProvider, RuntimePlatform};
    use sonafolio_speech::catalog::AssistantModel;
    let cancel = AtomicBool::new(false);
    let root = tempfile::tempdir().unwrap();
    let upstream = GithubRuntimeProvider
        .discover(
            RuntimePlatform::WindowsX86_64,
            "assistant-vulkan",
            None,
            &cancel,
        )
        .unwrap()
        .unwrap();
    let local = std::env::var_os("SONAFOLIO_TEST_GEMMA_12B").map(|p| {
        (
            std::path::PathBuf::from(p),
            AssistantModel::Gemma12B.sha256(),
        )
    });
    let activated = GithubRuntimeProvider
        .install(root.path(), &upstream, &cancel, |entry| {
            verify(upstream.id(), entry, local.as_ref(), None, &cancel)
        })
        .unwrap();
    assert_eq!(
        runtimes::latest_path(root.path(), upstream.id()).unwrap(),
        Some(activated)
    );
    println!(
        "Verified {} {} with local GPU{}",
        upstream.id(),
        upstream.version(),
        if local.is_some() {
            " and synthetic model inference"
        } else {
            ""
        }
    );
}
