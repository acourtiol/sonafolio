//! Select and install local transcription engines independently of model weights.
use super::{
    Reader,
    appearance::{Language, language},
    button,
    preferences::preference_file,
};
use gpui::{Context, PathPromptOptions, Role, div, prelude::*};
use sonafolio_speech::{
    RuntimeFallback,
    managed_runtime::{self, Compute, RuntimeAsset},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

#[cfg(all(windows, target_arch = "x86_64"))]
use std::sync::Mutex;
#[cfg(all(windows, target_arch = "x86_64"))]
use std::{thread, time::Instant};

#[cfg(all(windows, target_arch = "x86_64"))]
static AMD_GFX_ARCHITECTURE_CACHE: Mutex<Option<AmdGfxArchitectureCache>> = Mutex::new(None);

#[cfg(all(windows, target_arch = "x86_64"))]
#[derive(Clone)]
struct AmdGfxArchitectureCache {
    fingerprint: String,
    architectures: Vec<String>,
}

const GIB: u64 = 1024 * 1024 * 1024;
const BUNDLED: [Compute; 8] = [
    Compute::Cpu,
    Compute::Vulkan,
    Compute::Cuda,
    Compute::Rocm,
    Compute::Metal,
    Compute::CoreMl,
    Compute::Npu,
    Compute::FastFlowLmNpu,
];

#[derive(Default, Debug)]
struct Graphics {
    available: Option<u64>,
    amd: Option<u64>,
    intel: Option<u64>,
    nvidia: Option<u64>,
    /// Product names are used only for matching a pinned vendor runtime.
    adapter_names: Vec<String>,
    /// Stable PCI/driver fingerprint used by calibration and diagnostics.
    adapters: Vec<String>,
    /// Validated AMD GPU ISA names reported by the installed OpenCL driver.
    amd_architectures: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Engine {
    pub path: PathBuf,
    pub backend: Compute,
}

struct Transfer {
    asset: &'static RuntimeAsset,
    received: AtomicU64,
    cancelled: AtomicBool,
}

#[derive(Default)]
pub(super) struct SpeechEngines {
    pub preference: Compute,
    installed: Vec<Engine>,
    graphics: Graphics,
    transfer: Option<Arc<Transfer>>,
    openvino_probe_request: u64,
    ryzen_ai_300_series: bool,
    amd_npu_present: bool,
    intel_npu_present: bool,
    fastflowlm_ready: bool,
    hardware_probe_request: u64,
    amd_gfx_probe_request: u64,
    amd_gfx_probe_pending: Option<(u64, String)>,
    amd_gfx_probe_cache: Option<(String, Vec<String>)>,
}

impl SpeechEngines {
    pub fn from_preference(preference: Compute) -> Self {
        Self {
            preference,
            ..Self::default()
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Reader>) {
        self.graphics = graphics();
        let fingerprint = self.graphics.adapters.join("|");
        let mut amd_probe = None;
        if self.graphics.amd.is_some() && !fingerprint.is_empty() {
            if let Some((cached_fingerprint, architectures)) = &self.amd_gfx_probe_cache
                && cached_fingerprint == &fingerprint
            {
                self.graphics.amd_architectures = architectures.clone();
            } else if self
                .amd_gfx_probe_pending
                .as_ref()
                .is_none_or(|(_, pending_fingerprint)| pending_fingerprint != &fingerprint)
            {
                self.amd_gfx_probe_request = self.amd_gfx_probe_request.wrapping_add(1);
                let request = self.amd_gfx_probe_request;
                self.amd_gfx_probe_pending = Some((request, fingerprint.clone()));
                amd_probe = Some((request, fingerprint.clone()));
            }
        }
        self.ryzen_ai_300_series = detect_ryzen_ai_300_series();
        self.amd_npu_present = detect_amd_npu_device();
        self.intel_npu_present = detect_intel_npu_device();
        self.fastflowlm_ready = false;
        self.openvino_probe_request = self.openvino_probe_request.wrapping_add(1);
        let request = self.openvino_probe_request;
        self.hardware_probe_request = self.hardware_probe_request.wrapping_add(1);
        let hardware_request = self.hardware_probe_request;
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let _ = (cx, request, hardware_request, amd_probe);
        let managed = runtime_root();
        let mut installed = Vec::new();
        for backend in BUNDLED {
            let path = runtime_update_id(backend, &self.graphics)
                .and_then(|id| crate::runtime_updates::active_path(&id))
                .or_else(|| {
                    managed.as_deref().and_then(|root| {
                        let asset = self.asset_for_backend(backend)?;
                        managed_runtime::installed_executable(root, asset)
                    })
                })
                .or_else(|| bundled_executable(backend));
            if let Some(path) = path {
                installed.push(Engine { path, backend });
            }
        }
        self.installed = installed;
        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Some((request, probe_fingerprint)) = amd_probe {
            cx.spawn(async move |reader, cx| {
                let architectures = cx
                    .background_spawn(async move { probe_amd_gpu_architectures() })
                    .await;
                _ = reader.update(cx, |reader, cx| {
                    let engines = &mut reader.recording.engines;
                    if engines.amd_gfx_probe_pending.as_ref()
                        != Some(&(request, probe_fingerprint.clone()))
                    {
                        return;
                    }
                    engines.amd_gfx_probe_pending = None;
                    cache_amd_gfx_architectures(&probe_fingerprint, &architectures);
                    engines.amd_gfx_probe_cache = Some((probe_fingerprint.clone(), architectures));
                    engines.refresh(cx);
                    reader.scan_models(cx);
                    reader.refresh_local_setup(cx);
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        if self.amd_npu_present
            && let Some(runtime) = self.engine(Compute::FastFlowLmNpu)
        {
            let executable = runtime.path;
            cx.spawn(async move |reader, cx| {
                let result = cx
                    .background_spawn(async move {
                        sonafolio_speech::managed_runtime::fastflowlm::probe_device(&executable)
                            .map(|report| report.supports_whisper_npu2())
                    })
                    .await;
                _ = reader.update(cx, |reader, cx| {
                    let engines = &mut reader.recording.engines;
                    if engines.hardware_probe_request != hardware_request {
                        return;
                    }
                    engines.fastflowlm_ready = result.is_ok_and(|ready| ready);
                    reader.scan_models(cx);
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Some(python) = openvino_python() {
            let probe_python = python.clone();
            cx.spawn(async move |reader, cx| {
                let result = cx
                    .background_spawn(
                        async move { sonafolio_speech::openvino::probe(&probe_python) },
                    )
                    .await;
                _ = reader.update(cx, |reader, cx| {
                    let engines = &mut reader.recording.engines;
                    if engines.openvino_probe_request != request {
                        return;
                    }
                    if let Ok(probe) = result {
                        for device in [("NPU", Compute::OpenVinoNpu), ("GPU", Compute::OpenVinoGpu)]
                        {
                            if probe.devices.iter().any(|available| available == device.0) {
                                engines.installed.push(Engine {
                                    path: python.clone(),
                                    backend: device.1,
                                });
                            }
                        }
                    }
                    reader.scan_models(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn installing(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn resolve(&self, external: Option<&Path>) -> Option<Engine> {
        let external = external
            .filter(|path| path.is_absolute() && path.is_file())
            .map(Path::to_owned);
        match self.preference {
            Compute::Automatic => external
                .map(|path| Engine {
                    path,
                    backend: Compute::Automatic,
                })
                .or_else(|| {
                    if std::env::var_os("SONAFOLIO_WHISPER").is_some() {
                        external_whisper().map(|path| Engine {
                            path,
                            backend: Compute::Automatic,
                        })
                    } else {
                        self.best_acceleration(None)
                            .or_else(|| {
                                external_whisper().map(|path| Engine {
                                    path,
                                    backend: Compute::Automatic,
                                })
                            })
                            .or_else(|| self.cpu_engine())
                    }
                }),
            Compute::Cpu => external
                .map(|path| Engine {
                    path,
                    backend: Compute::Cpu,
                })
                .or_else(|| {
                    external_whisper().map(|path| Engine {
                        path,
                        backend: Compute::Cpu,
                    })
                })
                .or_else(|| self.cpu_engine()),
            Compute::FastFlowLmNpu if !self.fastflowlm_engine_available() => {
                self.best_acceleration(None).or_else(|| self.cpu_engine())
            }
            backend => self.engine(backend),
        }
    }

    /// Resolve an installed engine that can actually consume the selected
    /// model. An unavailable accelerator-specific encoder/model falls through
    /// to another compatible GPU path and then the CPU helper.
    pub fn resolve_for_model(&self, external: Option<&Path>, model: &Path) -> Option<Engine> {
        let primary = self.resolve(external);
        if let Some(engine) = primary
            .as_ref()
            .filter(|engine| engine_supports_model(engine.backend, model))
        {
            return Some(engine.clone());
        }
        automatic_order(
            &self.graphics,
            sonafolio_speech::supports_mlx(),
            self.ryzen_ai_engine_available(),
            self.fastflowlm_engine_available(),
            self.engine(Compute::OpenVinoNpu).is_some(),
            self.engine(Compute::OpenVinoGpu).is_some(),
        )
        .into_iter()
        .filter(|backend| {
            primary
                .as_ref()
                .is_none_or(|engine| engine.backend != *backend)
        })
        .find_map(|backend| {
            self.engine(backend)
                .filter(|engine| engine_supports_model(engine.backend, model))
        })
        .or_else(|| {
            self.cpu_engine()
                .filter(|engine| engine_supports_model(engine.backend, model))
        })
    }

    pub fn calibration_engines(&self, external: Option<&Path>) -> Vec<Engine> {
        let Some(primary) = self.resolve(external) else {
            return Vec::new();
        };
        if self.preference != Compute::Automatic {
            return vec![primary];
        }
        if primary.backend == Compute::Automatic {
            let mut cpu = primary.clone();
            cpu.backend = Compute::Cpu;
            return vec![primary, cpu];
        }
        automatic_order(
            &self.graphics,
            sonafolio_speech::supports_mlx(),
            self.ryzen_ai_engine_available(),
            self.fastflowlm_engine_available(),
            self.engine(Compute::OpenVinoNpu).is_some(),
            self.engine(Compute::OpenVinoGpu).is_some(),
        )
        .into_iter()
        .filter_map(|backend| self.engine(backend))
        .chain(self.cpu_engine())
        .collect()
    }

    pub fn calibration_device(&self) -> String {
        self.graphics.adapters.join(";")
    }

    fn engine(&self, backend: Compute) -> Option<Engine> {
        self.installed
            .iter()
            .find(|engine| engine.backend == backend && engine.path.is_file())
            .cloned()
    }

    pub fn engine_is_active(&self, expected: &Engine) -> bool {
        if expected.backend == Compute::Automatic {
            return expected.path.is_file();
        }
        let Some(active) = self.engine(expected.backend) else {
            return false;
        };
        if active.path != expected.path {
            return false;
        }
        match expected.backend {
            Compute::Npu => self.ryzen_ai_engine_available(),
            Compute::FastFlowLmNpu => self.fastflowlm_engine_available(),
            Compute::OpenVinoNpu | Compute::OpenVinoGpu => true,
            _ => true,
        }
    }

    fn ryzen_ai_engine_available(&self) -> bool {
        self.ryzen_ai_300_series && self.engine(Compute::Npu).is_some()
    }

    fn fastflowlm_engine_available(&self) -> bool {
        self.amd_npu_present
            && self.fastflowlm_ready
            && self.engine(Compute::FastFlowLmNpu).is_some()
            && runtime_root()
                .is_some_and(|root| managed_runtime::fastflowlm::model_is_available(&root))
    }

    pub fn supports_ryzen_ai_300_series(&self) -> bool {
        self.ryzen_ai_300_series
    }

    pub fn supports_openvino_hardware(&self) -> bool {
        self.intel_npu_present || self.graphics.intel.is_some()
    }

    pub fn onboarding_npu_asset(&self) -> Option<&'static RuntimeAsset> {
        if !npu_runtime_needed(
            self.ryzen_ai_300_series,
            self.engine(Compute::Npu).is_some(),
        ) {
            return None;
        }
        managed_runtime::available()
            .iter()
            .find(|asset| asset.backend == Compute::Npu)
    }

    pub fn supports_amd_fastflowlm_device(&self) -> bool {
        self.amd_npu_present
    }

    pub fn onboarding_cuda_asset(&self) -> Option<&'static RuntimeAsset> {
        #[cfg(all(windows, target_arch = "x86_64"))]
        if CUDA_DRIVER_READY.get() != Some(&true) {
            return None;
        }
        if needs_cuda_download(
            self.preference,
            self.graphics.nvidia,
            self.engine(Compute::Cuda).is_some(),
        ) {
            self.asset_for_backend(Compute::Cuda)
        } else {
            None
        }
    }

    pub fn onboarding_fastflowlm_asset(&self) -> Option<&'static RuntimeAsset> {
        if !npu_runtime_needed(self.amd_npu_present, self.fastflowlm_engine_available()) {
            return None;
        }
        managed_runtime::available()
            .iter()
            .find(|asset| asset.backend == Compute::FastFlowLmNpu)
    }

    pub fn fastflowlm_model_directory(&self) -> Option<PathBuf> {
        Some(managed_runtime::fastflowlm::model_directory(
            runtime_root()?.as_path(),
        ))
    }

    pub(crate) fn fastflowlm_legacy_root(&self) -> Option<PathBuf> {
        runtime_root()
    }

    /// Runtime pack IDs that are known to fit this machine but have no active
    /// signed upstream runtime yet. Setup can schedule these without parsing
    /// UI labels or guessing from CPU model names.
    pub fn suggested_runtime_pack_ids(&self) -> Vec<String> {
        let mut candidates = Vec::new();
        if cfg!(all(
            any(windows, target_os = "linux"),
            target_arch = "x86_64"
        )) && self.engine(Compute::Cpu).is_none()
        {
            candidates.push(Compute::Cpu);
        }
        if cfg!(all(windows, target_arch = "x86_64"))
            && matches!(self.preference, Compute::Automatic | Compute::Vulkan)
            && (self.graphics.available.is_some()
                && (self.graphics.nvidia.is_none() || self.preference == Compute::Vulkan))
        {
            candidates.push(Compute::Vulkan);
        }
        if self.graphics.nvidia.is_some() {
            candidates.push(Compute::Cuda);
        }
        if self.asset_for_backend(Compute::Rocm).is_some() {
            candidates.push(Compute::Rocm);
        }
        if sonafolio_speech::supports_mlx() {
            candidates.extend([Compute::CoreMl, Compute::Metal]);
        }
        if self.ryzen_ai_300_series {
            candidates.push(Compute::Npu);
        }
        if self.amd_npu_present {
            candidates.push(Compute::FastFlowLmNpu);
        }
        if self.intel_npu_present || self.graphics.intel.is_some() {
            candidates.extend([Compute::OpenVinoNpu, Compute::OpenVinoGpu]);
        }
        candidates
            .into_iter()
            .filter(|backend| self.engine(*backend).is_none())
            .filter_map(|backend| runtime_update_id(backend, &self.graphics))
            .filter(|id| crate::runtime_updates::active_path(id).is_none())
            .collect()
    }

    fn best_acceleration(&self, excluding: Option<Compute>) -> Option<Engine> {
        automatic_order(
            &self.graphics,
            sonafolio_speech::supports_mlx(),
            self.ryzen_ai_engine_available(),
            self.fastflowlm_engine_available(),
            self.engine(Compute::OpenVinoNpu).is_some(),
            self.engine(Compute::OpenVinoGpu).is_some(),
        )
        .into_iter()
        .filter(|backend| Some(*backend) != excluding)
        .find_map(|backend| self.engine(backend))
    }

    pub fn fallbacks(&self, primary: &Engine) -> Vec<RuntimeFallback> {
        if primary.backend == Compute::Cpu {
            return Vec::new();
        }
        let next =
            if self.preference == Compute::Automatic || primary.backend == Compute::FastFlowLmNpu {
                automatic_order(
                    &self.graphics,
                    sonafolio_speech::supports_mlx(),
                    self.ryzen_ai_engine_available(),
                    self.fastflowlm_engine_available(),
                    false,
                    false,
                )
                .into_iter()
                .filter(|backend| {
                    Some(*backend) != Some(primary.backend)
                        && !matches!(
                            backend,
                            Compute::FastFlowLmNpu | Compute::OpenVinoNpu | Compute::OpenVinoGpu
                        )
                })
                .find_map(|backend| self.engine(backend))
                .filter(|engine| engine.path != primary.path)
            } else {
                None
            };
        next.into_iter()
            .chain(self.cpu_engine())
            .map(|engine| RuntimeFallback {
                executable: engine.path,
                cpu_only: engine.backend == Compute::Cpu,
            })
            .collect()
    }

    pub fn cpu_engine(&self) -> Option<Engine> {
        self.engine(Compute::Cpu).or_else(|| {
            // Accelerated Whisper builds also provide a CPU path behind --no-gpu.
            self.installed
                .iter()
                .find(|engine| {
                    !matches!(
                        engine.backend,
                        Compute::Npu
                            | Compute::FastFlowLmNpu
                            | Compute::OpenVinoNpu
                            | Compute::OpenVinoGpu
                    ) && engine.path.is_file()
                })
                .cloned()
                .map(|mut engine| {
                    engine.backend = Compute::Cpu;
                    engine
                })
        })
    }

    fn recommended_asset(&self) -> Option<&'static RuntimeAsset> {
        let backend = match self.preference {
            Compute::Automatic if self.graphics.nvidia.is_some_and(|bytes| bytes >= 4 * GIB) => {
                Compute::Cuda
            }
            Compute::Automatic => Compute::Cpu,
            backend => backend,
        };
        if backend == Compute::Rocm {
            return self.asset_for_backend(backend);
        }
        let assets = managed_runtime::available();
        assets.iter().find(|asset| asset.backend == backend)
    }

    fn asset_for_backend(&self, backend: Compute) -> Option<&'static RuntimeAsset> {
        if backend == Compute::Rocm {
            return rocm_asset_for_graphics(&self.graphics).map(|asset| asset.runtime);
        }
        managed_runtime::available()
            .iter()
            .find(|asset| asset.backend == backend)
    }

    pub fn render_install_status(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let Some(transfer) = &self.transfer else {
            return div();
        };
        let label = backend_label(transfer.asset.backend, locale);
        let total = transfer.asset.bytes;
        let received = transfer.received.load(Ordering::Relaxed);
        let phase = if transfer.cancelled.load(Ordering::Relaxed) {
            locale
                .pick(
                    "Cancelling engine installation…",
                    "Annulation de l’installation du moteur…",
                )
                .to_owned()
        } else if received >= total {
            locale
                .pick(
                    "Verifying and preparing the engine…",
                    "Vérification et préparation du moteur…",
                )
                .to_owned()
        } else {
            let received = bytes_label(received);
            let total = bytes_label(total);
            locale.pick(
                format!("Installing {label} · {received} / {total}"),
                format!("Installation de {label} · {received} / {total}"),
            )
        };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(div().id("runtime-progress").role(Role::Status).child(phase))
            .child(button(
                "runtime-cancel",
                locale.pick("Cancel", "Annuler").into(),
                Reader::cancel_speech_engine_install,
                cx,
            ))
    }

    pub fn render_setup(
        &self,
        external: Option<&Path>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let current = self.resolve(external);
        let mut details = div().flex().flex_col().gap_2();
        if let Some(engine) = current {
            let backend = backend_label(engine.backend, locale);
            let label = locale.pick(
                format!("Transcription engine · {backend}"),
                format!("Moteur de transcription · {backend}"),
            );
            details = details.child(
                div()
                    .id("speech-runtime-active")
                    .role(Role::Status)
                    .aria_label(label.clone())
                    .text_sm()
                    .child(label),
            );
        } else if let Some(asset) = self.recommended_asset() {
            details = details.child(install_button(asset, cx));
        } else {
            details = details.child(div().text_sm().child(locale.pick(
                "Choose a transcription engine first.",
                "Choisissez d’abord un moteur de transcription.",
            )));
        }
        details
    }

    pub fn render_settings(
        &self,
        external: Option<&Path>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2().child(
            div()
                .id("transcription-engines-heading")
                .role(Role::Heading)
                .aria_level(3)
                .child(locale.pick("Transcription engines", "Moteurs de transcription")),
        );
        if self.installing() {
            return panel.child(self.render_install_status(cx));
        }
        panel = panel.child(self.render_setup(external, cx));
        let mut choices = div().flex().flex_wrap().gap_2();
        for backend in [
            Compute::Automatic,
            Compute::Cpu,
            Compute::Cuda,
            Compute::Rocm,
            Compute::Vulkan,
            Compute::Metal,
            Compute::CoreMl,
            Compute::Npu,
            Compute::FastFlowLmNpu,
            Compute::OpenVinoNpu,
            Compute::OpenVinoGpu,
        ] {
            if !matches!(backend, Compute::Automatic | Compute::Cpu)
                && self.asset_for_backend(backend).is_none()
                && self.engine(backend).is_none()
            {
                continue;
            }
            let label = match backend {
                Compute::Automatic => locale.pick("Automatic", "Automatique"),
                backend => backend_label(backend, locale),
            };
            choices = choices.child(if self.preference == backend {
                div()
                    .id(backend.as_str())
                    .role(Role::Status)
                    .rounded_md()
                    .px_3()
                    .py_2()
                    .bg(super::appearance::colors(cx).selected)
                    .child(label)
                    .into_any_element()
            } else {
                button(
                    backend.as_str(),
                    label.into(),
                    move |reader, cx| reader.set_speech_compute(backend, cx),
                    cx,
                )
                .into_any_element()
            });
        }
        panel = panel.child(choices);
        if external.is_some() {
            panel = panel.child(button(
                "clear-custom-whisper",
                locale
                    .pick(
                        "Clear custom engine path",
                        "Effacer le chemin du moteur personnalisé",
                    )
                    .into(),
                Reader::clear_custom_whisper,
                cx,
            ));
        }
        for asset in managed_runtime::available() {
            if asset.backend == Compute::Rocm {
                continue;
            }
            if self.engine(asset.backend).is_none() {
                let label = backend_label(asset.backend, locale);
                let button_text = locale.pick(
                    format!("Install {label} from file"),
                    format!("Installer {label} depuis un fichier"),
                );
                let row = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(
                        self.recommended_asset() != Some(asset)
                            || self.resolve(external).is_some()
                            || asset.backend == Compute::Npu,
                        |row| row.child(install_button(asset, cx)),
                    )
                    .child(button(
                        ("runtime-install-file", asset.backend as usize),
                        button_text,
                        move |reader, cx| reader.pick_speech_engine_archive(asset, cx),
                        cx,
                    ));
                panel = panel.child(row);
            }
        }
        panel
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn probe_amd_gpu_architectures() -> Vec<String> {
    let names = run_driver_probe("--probe-amd-gpus")
        .and_then(|output| serde_json::from_slice::<Vec<String>>(&output).ok())
        .filter(|names| names.len() <= 16)
        .unwrap_or_default();
    names
        .into_iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| {
            name.starts_with("gfx")
                && (5..=7).contains(&name.len())
                && name[3..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .collect()
}

#[cfg(all(windows, target_arch = "x86_64"))]
static CUDA_DRIVER_READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Called by the background inventory scanner before it prices onboarding downloads.
pub(super) fn check_cuda_driver() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if graphics().nvidia.is_some() {
        CUDA_DRIVER_READY.get_or_init(|| {
            run_driver_probe("--probe-cuda-driver")
                .and_then(|output| serde_json::from_slice::<i32>(&output).ok())
                .is_some_and(|version| version >= 12_040)
        });
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn run_driver_probe(argument: &str) -> Option<Vec<u8>> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    let mut child = Command::new(std::env::current_exe().ok()?)
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().ok()?;
                return (status.success() && output.stdout.len() <= 4096).then_some(output.stdout);
            }
            Ok(None) if started.elapsed() < Duration::from_secs(8) => {
                thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn cache_amd_gfx_architectures(fingerprint: &str, architectures: &[String]) {
    let value = Some(AmdGfxArchitectureCache {
        fingerprint: fingerprint.to_owned(),
        architectures: architectures.to_vec(),
    });
    match AMD_GFX_ARCHITECTURE_CACHE.lock() {
        Ok(mut cache) => *cache = value,
        Err(poisoned) => *poisoned.into_inner() = value,
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn cached_amd_gfx_architectures(fingerprint: &str) -> Vec<String> {
    let cached = match AMD_GFX_ARCHITECTURE_CACHE.lock() {
        Ok(cache) => cache.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    cached
        .filter(|cached| cached.fingerprint == fingerprint)
        .map_or_else(Vec::new, |cached| cached.architectures)
}

fn install_button(asset: &'static RuntimeAsset, cx: &mut Context<Reader>) -> impl IntoElement {
    let locale = language(cx);
    let name = backend_label(asset.backend, locale);
    let size = bytes_label(asset.bytes);
    let label = locale.pick(
        format!("Install {name} engine · {size}"),
        format!("Installer le moteur {name} · {size}"),
    );
    button(
        ("runtime-download", asset.backend as usize),
        label,
        move |reader, cx| reader.install_speech_engine(asset, None, cx),
        cx,
    )
}

fn backend_label(backend: Compute, locale: Language) -> &'static str {
    match backend {
        Compute::Automatic => locale.pick("Custom Whisper", "Whisper personnalisé"),
        Compute::Cpu => "CPU",
        Compute::Cuda => "CUDA (NVIDIA)",
        Compute::Rocm => "ROCm (AMD)",
        Compute::Vulkan => "Vulkan",
        Compute::Metal => "Metal",
        Compute::CoreMl => "Core ML encoder · CPU decoder",
        Compute::Npu => "Ryzen AI NPU · v1.8.4",
        Compute::FastFlowLmNpu => "AMD XDNA2 NPU · FastFlowLM experimental",
        Compute::OpenVinoNpu => "Intel OpenVINO NPU",
        Compute::OpenVinoGpu => "OpenVINO GPU",
    }
}

fn engine_supports_model(backend: Compute, model: &Path) -> bool {
    match backend {
        Compute::Npu => sonafolio_speech::has_vitisai_encoder(model),
        Compute::CoreMl => sonafolio_speech::has_coreml_encoder(model),
        Compute::OpenVinoNpu | Compute::OpenVinoGpu => {
            sonafolio_speech::openvino::model_is_installed(model)
        }
        _ => true,
    }
}

pub(super) fn describe_backend(backend: &str, locale: Language) -> Option<String> {
    let label = match backend.trim().to_ascii_lowercase().as_str() {
        "" | "unknown" | "auto" => return None,
        "cpu" => "CPU",
        "vulkan" => "Vulkan",
        "metal" => "Metal",
        "cuda" => "CUDA",
        "rocm" => "ROCm",
        "mlx" => "MLX Whisper",
        "coreml" => "Core ML",
        "npu" => "NPU",
        "openvino-gpu" => "OpenVINO GPU",
        "mixed" => locale.pick("Multiple backends", "Plusieurs moteurs"),
        _ => backend,
    };
    Some(label.to_owned())
}

pub(super) fn runtime_root() -> Option<PathBuf> {
    Some(preference_file()?.parent()?.join("runtimes"))
}

fn runtime_update_id(backend: Compute, graphics: &Graphics) -> Option<String> {
    let id = match backend {
        Compute::Cpu => "speech-cpu".to_owned(),
        Compute::Vulkan => "speech-vulkan".to_owned(),
        Compute::Cuda => "speech-cuda".to_owned(),
        Compute::Metal => "speech-metal".to_owned(),
        Compute::CoreMl => "speech-coreml".to_owned(),
        Compute::Npu => "speech-vitisai".to_owned(),
        Compute::FastFlowLmNpu => "speech-fastflowlm".to_owned(),
        Compute::OpenVinoNpu | Compute::OpenVinoGpu => "speech-openvino".to_owned(),
        Compute::Rocm => {
            let selected = rocm_asset_for_graphics(graphics)?;
            format!("speech-rocm-{}", selected.architecture)
        }
        Compute::Automatic => return None,
    };
    Some(id)
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn openvino_python() -> Option<PathBuf> {
    if let Some(path) = crate::runtime_updates::active_path("speech-openvino") {
        return Some(path);
    }
    let executable = std::env::current_exe().ok()?;
    let path = executable.parent()?.join("runtimes/openvino/python.exe");
    path.is_file().then_some(path)
}

fn bundled_executable(backend: Compute) -> Option<PathBuf> {
    let own_executable = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    if let Some(path) = crate::runtime_setup::macos_bundle_helper(
        &own_executable,
        match backend {
            Compute::Cpu => "whisper-cli-cpu",
            Compute::CoreMl => "whisper-cli-coreml",
            _ => cli_name(),
        },
    ) {
        return Some(path);
    }
    let path = own_executable
        .parent()?
        .join("runtimes/whisper")
        .join(backend.as_str())
        .join(cli_name());
    path.is_file().then_some(path)
}

fn cli_name() -> &'static str {
    if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    }
}

fn external_whisper() -> Option<PathBuf> {
    std::env::var_os("SONAFOLIO_WHISPER")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_file())
        .or_else(|| {
            let own_executable = std::env::current_exe().ok()?;
            let path = own_executable.parent()?.join(cli_name());
            path.is_file().then_some(path)
        })
}

fn detect_ryzen_ai_300_series() -> bool {
    #[cfg(target_os = "windows")]
    {
        let Ok(mut system) = sysinfo::System::new_all() else {
            return false;
        };
        system.refresh_cpu_list(sysinfo::CpuRefreshKind::everything());
        let brand = system
            .cpus()
            .first()
            .map(|cpu| cpu.brand())
            .unwrap_or_default();
        is_ryzen_ai_300_series(brand)
    }
    #[cfg(not(target_os = "windows"))]
    false
}

fn detect_amd_npu_device() -> bool {
    detect_compute_accelerator(is_amd_manufacturer)
}

fn detect_intel_npu_device() -> bool {
    detect_compute_accelerator(is_intel_manufacturer)
}

fn detect_compute_accelerator(matches_manufacturer: fn(&str) -> bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::{
            Win32::Devices::DeviceAndDriverInstallation::{
                DIGCF_PRESENT, SP_DEVINFO_DATA, SPDRP_MFG, SetupDiDestroyDeviceInfoList,
                SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
            },
            core::{GUID, PCWSTR},
        };

        const COMPUTE_ACCELERATOR_CLASS: GUID =
            GUID::from_u128(0xf01a9d53_3ff6_48d2_9f97_c8a7004be10c);
        let Ok(devices) = (unsafe {
            SetupDiGetClassDevsW(
                Some(&COMPUTE_ACCELERATOR_CLASS),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT,
            )
        }) else {
            return false;
        };
        let mut found = false;
        for index in 0..1024 {
            let mut device = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInfo(devices, index, &mut device) }.is_err() {
                break;
            }
            let mut manufacturer = vec![0_u8; 1024];
            if unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    devices,
                    &device,
                    SPDRP_MFG,
                    None,
                    Some(&mut manufacturer),
                    None,
                )
            }
            .is_ok()
                && property_string(&manufacturer)
                    .as_deref()
                    .is_some_and(matches_manufacturer)
            {
                found = true;
                break;
            }
        }
        let _ = unsafe { SetupDiDestroyDeviceInfoList(devices) };
        found
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = matches_manufacturer;
        false
    }
}

#[cfg(any(windows, test))]
fn property_string(bytes: &[u8]) -> Option<String> {
    let value = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|word| u16::from_le_bytes(*word))
        .take_while(|word| *word != 0)
        .collect::<Vec<_>>();
    (!value.is_empty()).then(|| String::from_utf16_lossy(&value))
}

fn is_amd_manufacturer(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value == "amd" || value == "amd inc." || value.starts_with("advanced micro devices")
}

fn is_intel_manufacturer(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value == "intel" || value.starts_with("intel corporation")
}

fn npu_runtime_needed(compatible_hardware: bool, runtime_installed: bool) -> bool {
    compatible_hardware && !runtime_installed
}

#[cfg(any(target_os = "windows", test))]
fn is_ryzen_ai_300_series(brand: &str) -> bool {
    let lower = brand.to_ascii_lowercase();
    lower.contains("ryzen ai")
        && lower
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|part| {
                part.len() == 3
                    && part.starts_with('3')
                    && part.bytes().all(|byte| byte.is_ascii_digit())
            })
}

fn needs_cuda_download(preference: Compute, budget: Option<u64>, installed: bool) -> bool {
    matches!(preference, Compute::Automatic | Compute::Cuda)
        && budget.is_some_and(|bytes| bytes >= 4 * GIB)
        && !installed
}

fn automatic_order(
    graphics: &Graphics,
    apple_silicon: bool,
    ryzen_ai_npu: bool,
    fastflowlm_npu: bool,
    openvino_npu: bool,
    openvino_gpu: bool,
) -> Vec<Compute> {
    if apple_silicon {
        return vec![Compute::CoreMl, Compute::Metal];
    }
    let mut order = Vec::new();
    if openvino_npu {
        order.push(Compute::OpenVinoNpu);
    }
    if ryzen_ai_npu {
        order.push(Compute::Npu);
    }
    if fastflowlm_npu {
        order.push(Compute::FastFlowLmNpu);
    }
    if graphics.nvidia.is_some_and(|bytes| bytes >= 4 * GIB) {
        order.push(Compute::Cuda);
    }
    if openvino_gpu && graphics.amd.is_none() && graphics.nvidia.is_none() {
        order.push(Compute::OpenVinoGpu);
    }
    if graphics.available.is_some() {
        order.push(Compute::Vulkan);
    }
    if rocm_memory_budget(graphics).is_some_and(|bytes| bytes >= 2 * GIB) {
        order.push(Compute::Rocm);
    }
    order
}

fn rocm_memory_budget(graphics: &Graphics) -> Option<u64> {
    rocm_asset_for_graphics(graphics)?;
    graphics.amd
}

fn rocm_asset_for_graphics(graphics: &Graphics) -> Option<managed_runtime::rocm::RocmAsset> {
    managed_runtime::rocm::asset_for_adapters_or_architectures(
        &graphics.adapter_names,
        &graphics.amd_architectures,
    )
}

pub(super) fn graphics_memory(available_ram: u64, backend: Compute) -> Option<u64> {
    match backend {
        Compute::Cpu | Compute::Npu | Compute::FastFlowLmNpu | Compute::OpenVinoNpu => None,
        Compute::OpenVinoGpu => graphics().available,
        Compute::Metal | Compute::CoreMl => sonafolio_speech::supports_mlx()
            .then(|| available_ram.saturating_sub(512 * 1024 * 1024)),
        Compute::Cuda => graphics().nvidia,
        Compute::Rocm => rocm_memory_budget(&graphics()),
        Compute::Automatic if sonafolio_speech::supports_mlx() => {
            Some(available_ram.saturating_sub(512 * 1024 * 1024))
        }
        Compute::Automatic | Compute::Vulkan => graphics().available,
    }
}

#[cfg(windows)]
fn graphics() -> Graphics {
    use windows::{
        Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
            DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice, IDXGIFactory1,
        },
        core::Interface,
    };
    let mut hardware = Graphics::default();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return hardware;
    };
    for adapter in (0..).map_while(|index| unsafe { factory.EnumAdapters1(index) }.ok()) {
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let description_end = desc
            .Description
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(desc.Description.len());
        let product_name = String::from_utf16_lossy(&desc.Description[..description_end]);
        if !product_name.trim().is_empty() {
            hardware.adapter_names.push(product_name.trim().to_owned());
        }
        // DXGI describes the display driver package shared by the adapter's user-mode drivers.
        let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok();
        hardware.adapters.push(format!(
            "{}:{}:{}:{}:{:?}",
            desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision, driver
        ));
        let Ok(adapter) = adapter.cast::<IDXGIAdapter3>() else {
            continue;
        };
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        if unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
            .is_err()
        {
            continue;
        }
        let limit = if desc.DedicatedVideoMemory == 0 {
            desc.SharedSystemMemory / 2
        } else {
            desc.DedicatedVideoMemory
        };
        let budget = Some(
            info.Budget
                .saturating_sub(info.CurrentUsage)
                .min(limit as u64),
        )
        .filter(|bytes| *bytes != 0);
        hardware.available = hardware.available.max(budget);
        match desc.VendorId {
            0x10de => hardware.nvidia = hardware.nvidia.max(budget),
            0x1002 => hardware.amd = hardware.amd.max(budget),
            0x8086 => hardware.intel = hardware.intel.max(budget),
            _ => {}
        }
    }
    hardware.adapters.sort_unstable();
    let fingerprint = hardware.adapters.join("|");
    hardware.amd_architectures = cached_amd_gfx_architectures(&fingerprint);
    #[cfg(target_arch = "x86_64")]
    if CUDA_DRIVER_READY.get() == Some(&false) {
        hardware.nvidia = None;
    }
    hardware
}

#[cfg(not(windows))]
fn graphics() -> Graphics {
    Graphics::default()
}

fn bytes_label(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

impl Reader {
    fn set_speech_compute(&mut self, backend: Compute, cx: &mut Context<Self>) {
        if self.recording.engines.installing()
            || self.recording.model_guide.testing_models()
            || self.local_setup.installing()
            || self.loading
        {
            return;
        }
        self.recording.engines.preference = backend;
        self.status.clear();
        if self.recording.visible || self.settings_open {
            self.scan_models(cx);
        }
        self.save_preferences();
        cx.notify();
    }

    fn pick_speech_engine_archive(&mut self, asset: &'static RuntimeAsset, cx: &mut Context<Self>) {
        if self.recording.engines.installing()
            || self.recording.model_guide.testing_models()
            || self.local_setup.installing()
            || self.loading
        {
            return;
        }
        let archive = asset.archive;
        let prompt =
            language(cx).pick(format!("Choose {archive}"), format!("Choisissez {archive}"));
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        self.loading = true;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let selection = selected.await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match selection {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            reader.install_speech_engine(asset, Some(path), cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        reader.status = language(cx)
                            .pick(
                                "Could not open the file picker.",
                                "Impossible d’ouvrir le sélecteur de fichiers.",
                            )
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_speech_engine(
        &mut self,
        asset: &'static RuntimeAsset,
        archive: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.recording.downloading_tools()
            || self.recording.model_guide.testing_models()
            || self.local_setup.installing()
            || self.loading
        {
            return;
        }
        let rocm_asset = if asset.backend == Compute::Rocm {
            let Some(selected) = rocm_asset_for_graphics(&self.recording.engines.graphics) else {
                self.status = language(cx)
                    .pick(
                        "This GPU is not supported by the optional ROCm engine.",
                        "Ce GPU n’est pas pris en charge par le moteur ROCm facultatif.",
                    )
                    .into();
                cx.notify();
                return;
            };
            if selected.runtime != asset {
                self.status = language(cx)
                    .pick("The supported GPU changed. Refresh engine discovery and try again.", "Le GPU pris en charge a changé. Actualisez la détection des moteurs et réessayez.")
                    .into();
                cx.notify();
                return;
            }
            Some(selected)
        } else {
            None
        };
        let locale = language(cx);
        let Some(root) = runtime_root() else {
            self.status = locale
                .pick(
                    "Could not find the app’s settings folder.",
                    "Impossible de trouver le dossier de paramètres de l’application.",
                )
                .into();
            cx.notify();
            return;
        };
        let transfer = Arc::new(Transfer {
            asset,
            received: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        });
        self.recording.engines.transfer = Some(Arc::clone(&transfer));
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    if let Some(rocm_asset) = rocm_asset {
                        if archive.is_some() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "ROCm installation uses its verified multi-archive package.",
                            ));
                        }
                        managed_runtime::rocm::install(
                            &root,
                            rocm_asset,
                            None,
                            &transfer.cancelled,
                            &transfer.received,
                        )
                    } else {
                        managed_runtime::install(
                            &root,
                            asset,
                            archive.as_deref(),
                            &transfer.cancelled,
                            &transfer.received,
                        )
                    }
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.engines.transfer = None;
                match result {
                    Ok(_) => {
                        reader.recording.engines.refresh(cx);
                        if reader.recording.visible || reader.settings_open {
                            reader.scan_models(cx);
                        }
                        reader.status = locale
                            .pick(
                                "Transcription engine ready.",
                                "Moteur de transcription prêt.",
                            )
                            .into();
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        reader.status = locale
                            .pick(
                                "Engine installation cancelled.",
                                "Installation du moteur annulée.",
                            )
                            .into();
                    }
                    Err(error) => {
                        reader.status = locale.pick(
                            format!("Could not install the transcription engine. {error}"),
                            format!("Impossible d’installer le moteur de transcription. {error}"),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        let active = reader.recording.engines.installing();
                        if active {
                            cx.notify();
                        }
                        active
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn cancel_speech_engine_install(&mut self, cx: &mut Context<Self>) {
        if let Some(transfer) = &self.recording.engines.transfer {
            transfer.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ryzen_ai_300_series_is_eligible_for_the_pinned_vitis_runtime() {
        assert!(is_ryzen_ai_300_series("AMD Ryzen AI 9 HX 370"));
        assert!(is_ryzen_ai_300_series("AMD Ryzen AI MAX+ 395"));
        assert!(!is_ryzen_ai_300_series("AMD Ryzen AI 9 HX 270"));
        assert!(!is_ryzen_ai_300_series("AMD Ryzen 7 9800X3D"));
    }

    #[test]
    fn amd_manufacturer_matching_is_conservative_for_compute_devices() {
        assert!(is_amd_manufacturer("Advanced Micro Devices, Inc."));
        assert!(is_amd_manufacturer("AMD"));
        assert!(!is_amd_manufacturer("NVIDIA Corporation"));
        assert!(!is_amd_manufacturer("Generic AMD-compatible device"));
        assert!(is_intel_manufacturer("Intel Corporation"));
        assert!(!is_intel_manufacturer("Generic Intel-compatible device"));
        assert_eq!(
            property_string(&[b'A', 0, b'M', 0, b'D', 0, 0, 0]).as_deref(),
            Some("AMD")
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_setupapi_does_not_infer_an_npu_from_amd_cpu_or_gpu() {
        if std::env::var_os("SONAFOLIO_REQUIRE_NO_AMD_NPU").is_none() {
            return;
        }
        assert!(
            !detect_amd_npu_device(),
            "the test desktop has an RX GPU and Ryzen CPU but no AMD NPU"
        );
    }

    #[test]
    fn onboarding_queues_cuda_on_a_fresh_compatible_machine() {
        assert!(needs_cuda_download(
            Compute::Automatic,
            Some(4 * GIB),
            false
        ));
        assert!(!needs_cuda_download(Compute::Cpu, Some(12 * GIB), false));
        assert!(!needs_cuda_download(Compute::Automatic, None, false));
        assert!(!needs_cuda_download(
            Compute::Automatic,
            Some(3 * GIB),
            false
        ));
        assert!(!needs_cuda_download(
            Compute::Automatic,
            Some(12 * GIB),
            true
        ));
    }

    #[test]
    fn onboarding_recommends_npu_runtime_only_when_compatible_and_missing() {
        assert!(npu_runtime_needed(true, false));
        assert!(!npu_runtime_needed(true, true));
        assert!(!npu_runtime_needed(false, false));
    }

    #[test]
    fn rocm_update_id_uses_product_name_while_calibration_keeps_fingerprint() {
        let hardware = Graphics {
            adapter_names: vec!["AMD Radeon RX 9070 XT".to_owned()],
            adapters: vec!["1002:7550:1043:89:driver".to_owned()],
            ..Graphics::default()
        };
        assert_eq!(
            runtime_update_id(Compute::Rocm, &hardware).as_deref(),
            Some("speech-rocm-gfx1201")
        );
        let fingerprint_only = Graphics {
            adapters: vec!["1002:7550:1043:89:driver".to_owned()],
            ..Graphics::default()
        };
        assert_eq!(runtime_update_id(Compute::Rocm, &fingerprint_only), None);
    }

    #[test]
    fn driver_isa_offers_rocm_for_unrecognized_future_product_names() {
        let graphics = Graphics {
            available: Some(12 * GIB),
            amd: Some(12 * GIB),
            adapter_names: vec!["Unrecognized future Radeon product".to_owned()],
            amd_architectures: vec!["gfx1201".to_owned()],
            ..Graphics::default()
        };
        let asset = rocm_asset_for_graphics(&graphics).unwrap();
        assert_eq!(asset.architecture, "gfx1201");
        assert_eq!(
            runtime_update_id(Compute::Rocm, &graphics).as_deref(),
            Some("speech-rocm-gfx1201")
        );
        assert_eq!(rocm_memory_budget(&graphics), Some(12 * GIB));

        let mismatched = Graphics {
            amd_architectures: vec!["gfx1100".to_owned()],
            adapter_names: vec!["AMD Radeon RX 9070 XT".to_owned()],
            ..graphics
        };
        assert_eq!(rocm_memory_budget(&mismatched), None);
        assert_eq!(runtime_update_id(Compute::Rocm, &mismatched), None);
    }

    #[test]
    fn model_incompatible_preferred_accelerator_falls_back_to_cpu() {
        let directory = tempfile::tempdir().unwrap();
        let model = directory.path().join("ggml-base.bin");
        let coreml = directory.path().join("whisper-coreml");
        let cpu = directory.path().join("whisper-cpu");
        std::fs::write(&model, b"model").unwrap();
        std::fs::write(&coreml, b"engine").unwrap();
        std::fs::write(&cpu, b"engine").unwrap();
        let engines = SpeechEngines {
            preference: Compute::CoreMl,
            installed: vec![
                Engine {
                    path: coreml,
                    backend: Compute::CoreMl,
                },
                Engine {
                    path: cpu.clone(),
                    backend: Compute::Cpu,
                },
            ],
            ..SpeechEngines::default()
        };
        let resolved = engines.resolve_for_model(None, &model).unwrap();
        assert_eq!(resolved.backend, Compute::Cpu);
        assert_eq!(resolved.path, cpu);
    }

    #[test]
    fn automatic_prefers_platform_acceleration_when_sufficient_memory_is_available() {
        assert_eq!(
            automatic_order(&Graphics::default(), true, false, false, false, false),
            [Compute::CoreMl, Compute::Metal]
        );
        assert!(
            automatic_order(&Graphics::default(), false, false, false, false, false).is_empty()
        );
        assert_eq!(
            automatic_order(&Graphics::default(), false, true, false, false, false),
            [Compute::Npu]
        );
        let amd = Graphics {
            available: Some(12 * GIB),
            amd: Some(12 * GIB),
            adapter_names: vec!["AMD Radeon RX 9070 XT".to_owned()],
            nvidia: None,
            ..Graphics::default()
        };
        assert_eq!(
            automatic_order(&amd, false, false, false, false, false),
            [Compute::Vulkan, Compute::Rocm]
        );
        let unsupported_amd = Graphics {
            available: Some(12 * GIB),
            amd: Some(12 * GIB),
            adapter_names: vec!["AMD Radeon RX 7900 XTX".to_owned()],
            ..Graphics::default()
        };
        assert_eq!(rocm_memory_budget(&unsupported_amd), None);
        assert_eq!(
            automatic_order(&unsupported_amd, false, false, false, false, false),
            [Compute::Vulkan]
        );
        assert_eq!(rocm_memory_budget(&amd), Some(12 * GIB));
        let nvidia = Graphics {
            available: Some(16 * GIB),
            amd: None,
            nvidia: Some(8 * GIB),
            ..Graphics::default()
        };
        assert_eq!(
            automatic_order(&nvidia, false, false, false, false, false),
            [Compute::Cuda, Compute::Vulkan]
        );
        let low_memory = Graphics {
            available: Some(GIB),
            amd: None,
            nvidia: Some(GIB),
            ..Graphics::default()
        };
        assert_eq!(
            automatic_order(&low_memory, false, false, false, false, false),
            [Compute::Vulkan]
        );
        assert_eq!(
            automatic_order(
                &Graphics {
                    available: Some(GIB),
                    ..Graphics::default()
                },
                false,
                false,
                false,
                true,
                true,
            ),
            [Compute::OpenVinoNpu, Compute::OpenVinoGpu, Compute::Vulkan]
        );
        assert_eq!(
            automatic_order(&amd, false, false, false, false, true),
            [Compute::Vulkan, Compute::Rocm]
        );
        assert_eq!(
            automatic_order(&Graphics::default(), false, false, true, false, false),
            [Compute::FastFlowLmNpu]
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_dxgi_products_offer_the_matching_rocm_runtime() {
        if std::env::var_os("SONAFOLIO_REQUIRE_RX9070XT").is_none() {
            return;
        }
        let hardware = graphics();
        assert!(
            hardware
                .adapter_names
                .iter()
                .any(|name| name.contains("9070 XT")),
            "DXGI product names did not include RX 9070 XT: {:?}",
            hardware.adapter_names
        );
        let asset = rocm_asset_for_graphics(&hardware)
            .expect("the discovered RX 9070 XT should offer a ROCm runtime");
        assert_eq!(asset.architecture, "gfx1201");
        assert_eq!(
            runtime_update_id(Compute::Rocm, &hardware).as_deref(),
            Some("speech-rocm-gfx1201")
        );
        assert_eq!(rocm_memory_budget(&hardware), hardware.amd);
        let engines = SpeechEngines {
            graphics: hardware,
            ..SpeechEngines::default()
        };
        assert!(engines.asset_for_backend(Compute::Rocm).is_some());
        assert!(
            !engines
                .graphics
                .adapters
                .iter()
                .any(|adapter| adapter.contains("9070")),
            "calibration fingerprint unexpectedly became a product name"
        );
    }
}
