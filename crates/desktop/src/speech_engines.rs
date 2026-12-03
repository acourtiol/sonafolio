//! Select and install local transcription engines independently of model weights.
use super::{
    Reader,
    appearance::{Language, language},
    button,
    preferences::preference_file,
};
use gpui::{Context, PathPromptOptions, Role, div, prelude::*};
use localscribe_speech::{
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

const GIB: u64 = 1024 * 1024 * 1024;
const BUNDLED: [Compute; 6] = [
    Compute::Cpu,
    Compute::Vulkan,
    Compute::Cuda,
    Compute::Rocm,
    Compute::Metal,
    Compute::Npu,
];

#[derive(Default, Debug)]
struct Graphics {
    available: Option<u64>,
    amd: Option<u64>,
    nvidia: Option<u64>,
    adapters: Vec<String>,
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
}

impl SpeechEngines {
    pub fn from_preference(preference: Compute) -> Self {
        Self {
            preference,
            ..Self::default()
        }
    }

    pub fn refresh(&mut self) {
        self.graphics = graphics();
        let managed = runtime_root();
        let mut installed = Vec::new();
        for backend in BUNDLED {
            let path = managed
                .as_deref()
                .and_then(|root| {
                    let asset = managed_runtime::available()
                        .iter()
                        .find(|asset| asset.backend == backend)?;
                    managed_runtime::installed_executable(root, asset)
                })
                .or_else(|| bundled_executable(backend));
            if let Some(path) = path {
                installed.push(Engine { path, backend });
            }
        }
        self.installed = installed;
    }

    pub fn installing(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn resolve(&self, external: Option<&Path>) -> Option<Engine> {
        let external = external
            .filter(|path| path.is_absolute() && path.is_file())
            .map(Path::to_owned)
            .or_else(external_whisper);
        match self.preference {
            Compute::Automatic => external
                .map(|path| Engine {
                    path,
                    backend: Compute::Automatic,
                })
                .or_else(|| self.best_acceleration(None).or_else(|| self.cpu_engine())),
            Compute::Cpu => external
                .map(|path| Engine {
                    path,
                    backend: Compute::Cpu,
                })
                .or_else(|| self.cpu_engine()),
            backend => self.engine(backend),
        }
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
        automatic_order(&self.graphics, localscribe_speech::supports_mlx())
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

    fn best_acceleration(&self, excluding: Option<Compute>) -> Option<Engine> {
        automatic_order(&self.graphics, localscribe_speech::supports_mlx())
            .into_iter()
            .filter(|backend| Some(*backend) != excluding)
            .find_map(|backend| self.engine(backend))
    }

    pub fn fallbacks(&self, primary: &Engine) -> Vec<RuntimeFallback> {
        if primary.backend == Compute::Cpu {
            return Vec::new();
        }
        let next = if self.preference == Compute::Automatic {
            self.best_acceleration(Some(primary.backend))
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
                .find(|engine| engine.backend != Compute::Npu && engine.path.is_file())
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
        let assets = managed_runtime::available();
        assets.iter().find(|asset| asset.backend == backend)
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
            Compute::Npu,
        ] {
            if !matches!(backend, Compute::Automatic | Compute::Cpu)
                && !managed_runtime::available()
                    .iter()
                    .any(|asset| asset.backend == backend)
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
                        self.recommended_asset() != Some(asset) || self.resolve(external).is_some(),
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
        "mixed" => locale.pick("Multiple backends", "Plusieurs moteurs"),
        _ => backend,
    };
    Some(label.to_owned())
}

fn runtime_root() -> Option<PathBuf> {
    Some(preference_file()?.parent()?.join("runtimes"))
}

fn bundled_executable(backend: Compute) -> Option<PathBuf> {
    let own_executable = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    if backend == Compute::Metal
        && let Some(path) = crate::runtime_setup::macos_bundle_helper(&own_executable, cli_name())
    {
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
    std::env::var_os("LOCALSCRIBE_WHISPER")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_file())
        .or_else(|| {
            let own_executable = std::env::current_exe().ok()?;
            let path = own_executable.parent()?.join(cli_name());
            path.is_file().then_some(path)
        })
}

fn automatic_order(graphics: &Graphics, apple_silicon: bool) -> Vec<Compute> {
    if apple_silicon {
        return vec![Compute::Metal];
    }
    let mut order = Vec::new();
    if graphics.nvidia.is_some_and(|bytes| bytes >= 4 * GIB) {
        order.push(Compute::Cuda);
    }
    if graphics.amd.is_some_and(|bytes| bytes >= 2 * GIB) {
        order.push(Compute::Rocm);
    }
    if graphics.available.is_some() {
        order.push(Compute::Vulkan);
    }
    order
}

pub(super) fn graphics_memory(available_ram: u64, backend: Compute) -> Option<u64> {
    match backend {
        Compute::Cpu | Compute::Npu | Compute::FastFlowLmNpu | Compute::OpenVinoNpu => None,
        Compute::OpenVinoGpu => graphics().available,
        Compute::Metal | Compute::CoreMl => localscribe_speech::supports_mlx()
            .then(|| available_ram.saturating_sub(512 * 1024 * 1024)),
        Compute::Cuda => graphics().nvidia,
        Compute::Rocm => graphics().amd,
        Compute::Automatic if localscribe_speech::supports_mlx() => {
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
            _ => {}
        }
    }
    hardware.adapters.sort_unstable();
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
                    managed_runtime::install(
                        &root,
                        asset,
                        archive.as_deref(),
                        &transfer.cancelled,
                        &transfer.received,
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.engines.transfer = None;
                match result {
                    Ok(_) => {
                        reader.recording.engines.refresh();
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
    fn automatic_prefers_platform_acceleration_when_sufficient_memory_is_available() {
        assert_eq!(
            automatic_order(&Graphics::default(), true),
            [Compute::Metal]
        );
        assert!(automatic_order(&Graphics::default(), false).is_empty());
        let amd = Graphics {
            available: Some(12 * GIB),
            amd: Some(12 * GIB),
            nvidia: None,
            ..Graphics::default()
        };
        assert_eq!(
            automatic_order(&amd, false),
            [Compute::Rocm, Compute::Vulkan]
        );
        let nvidia = Graphics {
            available: Some(16 * GIB),
            amd: None,
            nvidia: Some(8 * GIB),
            ..Graphics::default()
        };
        assert_eq!(
            automatic_order(&nvidia, false),
            [Compute::Cuda, Compute::Vulkan]
        );
        let low_memory = Graphics {
            available: Some(GIB),
            amd: None,
            nvidia: Some(GIB),
            ..Graphics::default()
        };
        assert_eq!(automatic_order(&low_memory, false), [Compute::Vulkan]);
    }
}
