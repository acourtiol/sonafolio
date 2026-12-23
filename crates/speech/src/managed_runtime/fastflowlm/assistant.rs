//! Text generation using the same private, process-verified transport as the speech engine.
use super::{ARCHIVE_BYTES, ASSET, EXECUTABLE, runtime_dir};
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

#[derive(Deserialize)]
pub struct Model<'a> {
    pub tag: &'a str,
    pub repository: &'a str,
    pub revision: &'a str,
    #[serde(borrow)]
    files: Vec<Part<'a>>,
}

#[derive(Deserialize)]
struct Part<'a> {
    file: &'a str,
    size: u64,
    sha256: &'a str,
}

pub fn model(name: &str) -> Option<Model<'static>> {
    let mut models: std::collections::HashMap<&str, Model<'static>> =
        serde_json::from_str(include_str!("../../../../../build/FastFlowLM.json")).ok()?;
    models.remove(name)
}

pub fn executable(dir: &Path) -> PathBuf {
    runtime_dir(dir, &ASSET).join(EXECUTABLE)
}

impl Model<'static> {
    pub fn weights(&self) -> (u64, &'static str) {
        let w = self
            .files
            .iter()
            .find(|f| f.file == "model.q4nx")
            .expect("built-in model");
        (w.size, w.sha256)
    }

    pub fn bytes(&self) -> u64 {
        ARCHIVE_BYTES + self.files.iter().map(|f| f.size).sum::<u64>()
    }

    pub fn install(&self, dir: &Path, cancel: &AtomicBool, received: &AtomicU64) -> io::Result<()> {
        super::install_runtime(dir, &ASSET, None, cancel, received, false)?;
        let dest = dir.join("models").join(self.repository);
        std::fs::create_dir(dir.join("models"))?;
        std::fs::create_dir(&dest)?;
        let mut offset = ARCHIVE_BYTES;
        for f in &self.files {
            crate::download::stage_pinned(
                &format!(
                    "https://huggingface.co/FastFlowLM/{}/resolve/{}/{}",
                    self.repository, self.revision, f.file
                ),
                f.size,
                f.sha256,
                &dest.join(f.file),
                cancel,
                |bytes| received.store(offset + bytes, Ordering::Relaxed),
                None,
            )?;
            offset += f.size;
        }
        Ok(())
    }
}

pub struct Request<'a> {
    pub executable: &'a Path,
    pub weights: &'a Path,
    pub system: &'a str,
    pub prompt: &'a str,
    pub context: usize,
    pub output: usize,
    pub temperature: f32,
}

#[cfg(not(all(any(windows, target_os = "linux"), target_arch = "x86_64")))]
pub fn generate(_: Request<'_>, _: &AtomicBool, _: Instant) -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "FastFlowLM needs Windows or Linux x64.",
    ))
}

#[cfg(any(test, all(any(windows, target_os = "linux"), target_arch = "x86_64")))]
fn answer(reply: &serde_json::Value) -> io::Result<String> {
    let choice = &reply["choices"][0];
    if choice["finish_reason"] == "length"
        || choice["message"]["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty())
    {
        return Err(io::Error::other("Incomplete FastFlowLM answer."));
    }
    choice["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 * 1024)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("Invalid FastFlowLM answer."))
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
pub fn generate(req: Request<'_>, cancel: &AtomicBool, deadline: Instant) -> io::Result<String> {
    use crate::download::{check_cancelled, verify_contents};
    use std::fs::{File, symlink_metadata};
    check_cancelled(cancel)?;
    let dir = req
        .weights
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|d| d.is_absolute())
        .ok_or_else(|| io::Error::other("Missing model folder."))?;
    let m = ["amd-e2b", "amd-e4b", "amd-12b"]
        .into_iter()
        .filter_map(model)
        .find(|m| dir.join("models").join(m.repository).join("model.q4nx") == req.weights)
        .ok_or_else(|| io::Error::other("Unknown AMD model."))?;
    if req.executable != executable(dir)
        || !symlink_metadata(req.executable)?.is_file()
        || !(2048..=32768).contains(&req.context)
    {
        return Err(io::Error::other("Invalid FastFlowLM configuration."));
    }
    let runtime = runtime_dir(dir, &ASSET);
    #[cfg(windows)]
    super::verify_runtime_files(&runtime, cancel)?;
    #[cfg(target_os = "linux")]
    super::verify_runtime_files_linux(&runtime, cancel)?;
    let folder = dir.join("models").join(m.repository);
    if !symlink_metadata(dir.join("models"))?.is_dir() || !symlink_metadata(&folder)?.is_dir() {
        return Err(io::Error::other("Invalid AMD model folder."));
    }
    for f in &m.files {
        let path = folder.join(f.file);
        if !symlink_metadata(&path)?.is_file() {
            return Err(io::Error::other("Invalid AMD model file."));
        }
        verify_contents(&mut File::open(path)?, f.size, f.sha256, cancel)?;
    }
    for entry in folder.read_dir()? {
        let name = entry?.file_name();
        if name != ".sonafolio-downloads" && !m.files.iter().any(|f| name == f.file) {
            return Err(io::Error::other("Unexpected file in AMD model folder."));
        }
    }
    if !super::probe_device(req.executable)?.supports_current_platform() {
        return Err(io::Error::other("AMD XDNA2 is unavailable."));
    }
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(io::ErrorKind::TimedOut)?;
    let mut session = super::Session::start_verified(
        req.executable,
        dir,
        &[m.tag, "--ctx-len", &req.context.to_string()],
        remaining,
        cancel,
    )?;
    let payload = serde_json::json!({"model":m.tag,"stream":false,"think":false,"temperature":req.temperature,"max_tokens":req.output,
        "messages":[{"role":"system","content":req.system},{"role":"user","content":req.prompt}]});
    let (reply, active) = session.observe_npu(|port, pid| {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        super::pilot::native::post_verified(
            port,
            pid,
            "/v1/chat/completions",
            payload,
            cancel,
            deadline,
        )
    })?;
    if !active {
        return Err(io::Error::other(
            "FastFlowLM did not demonstrate AMD NPU activity.",
        ));
    }
    answer(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_has_complete_pinned_models() {
        for name in ["amd-e2b", "amd-e4b", "amd-12b"] {
            let m = model(name).unwrap();
            assert_eq!(m.revision.len(), 40);
            assert!(m.bytes() > m.weights().0);
            for f in &m.files {
                assert_eq!(Path::new(f.file).file_name().unwrap(), f.file);
                assert_eq!(hex::decode(f.sha256).unwrap().len(), 32);
            }
            assert!(m.files.iter().any(|f| f.file == "tokenizer.json"));
        }
        assert!(model("../amd-e2b").is_none());
    }
    #[test]
    fn only_complete_text_answers_are_used() {
        let mut reply = serde_json::json!({"choices":[{"finish_reason":"stop","message":{"content":"Friday"}}]});
        assert_eq!(answer(&reply).unwrap(), "Friday");
        reply["choices"][0]["finish_reason"] = "length".into();
        assert!(answer(&reply).is_err());
        assert!(answer(&serde_json::json!({"error":"busy"})).is_err());
    }
}
