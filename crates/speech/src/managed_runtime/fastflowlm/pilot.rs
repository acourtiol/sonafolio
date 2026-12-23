//! Synthetic generation and retrieval checks for the pinned FastFlowLM runtime.

use std::{io, path::Path, sync::atomic::AtomicBool, time::Duration};

#[derive(Clone, Copy, Debug)]
pub enum Workload {
    Chat,
    Embeddings,
}

#[derive(Debug)]
pub struct BenchmarkResult {
    pub startup: Duration,
    pub requests: Duration,
    pub quality_passed: bool,
}

/// Run a fixed synthetic workload through Sonafolio's verified XDNA2 runtime.
/// The returned measurements require observed NPU activity from the spawned process.
pub fn benchmark(
    runtime_root: &Path,
    workload: Workload,
    cancelled: &AtomicBool,
) -> io::Result<BenchmarkResult> {
    #[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
    {
        native::benchmark(runtime_root, workload, cancelled)
    }

    #[cfg(not(all(any(windows, target_os = "linux"), target_arch = "x86_64")))]
    {
        let _ = (runtime_root, workload, cancelled);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The FastFlowLM pilot requires x86-64 Windows or Linux and an AMD XDNA2 NPU.",
        ))
    }
}

#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
pub(super) mod native {
    use super::{BenchmarkResult, Workload};
    use crate::download::{check_cancelled, download_to_temp, verify_contents};
    use crate::managed_runtime::fastflowlm::{
        ASSET, ModelFile, Session, base_dir, connect_verified, installed_executable,
        model_directory, probe_device, read_http_response, verify_runtime_for_execution,
    };
    use serde_json::{Value, json};
    use std::{
        fs::{self, File},
        io::{self, Write},
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, AtomicU64},
        time::{Duration, Instant},
    };

    struct Model {
        name: &'static str,
        tag: &'static str,
        revision: &'static str,
        files: [ModelFile; 4],
    }

    const CHAT: Model = Model {
        name: "Qwen3-0.6B-NPU2",
        tag: "qwen3:0.6b",
        revision: "b584799232c962f693e0e5be99606fc4eca6811e",
        files: [
            ModelFile {
                name: "config.json",
                bytes: 869,
                sha256: "8a5ec72f5c96766168a4024f88d70841ae341900a0c84fd4fd23f8eeae16c6a7",
            },
            ModelFile {
                name: "model.q4nx",
                bytes: 683_820_832,
                sha256: "db8dec4dff653817218ff920c5d25d28d1805512906485e654f03980053fa667",
            },
            ModelFile {
                name: "tokenizer.json",
                bytes: 11_422_654,
                sha256: "aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4",
            },
            ModelFile {
                name: "tokenizer_config.json",
                bytes: 10_055,
                sha256: "51015f78470ac7f7b8c128a6b6ee31a0081285a453db4caba9d46104063908a2",
            },
        ],
    };

    const EMBEDDINGS: Model = Model {
        name: "Embedding-Gemma-300M-NPU2",
        tag: "embed-gemma:300m",
        revision: "2b760c65cc3841ff54a027e21391994efb2314bc",
        files: [
            ModelFile {
                name: "config.json",
                bytes: 1_515,
                sha256: "31825c43a0b1bc1939e34fe508211cb949771dd33aca9364e825eed360669c51",
            },
            ModelFile {
                name: "model.q4nx",
                bytes: 615_197_168,
                sha256: "dd2ecad094d1013b440820a8bc880aeb180972bc2aee1117626850620f791024",
            },
            ModelFile {
                name: "tokenizer.json",
                bytes: 33_385_008,
                sha256: "6852f8d561078cc0cebe70ca03c5bfdd0d60a45f9d2e0e1e4cc05b68e9ec329e",
            },
            ModelFile {
                name: "tokenizer_config.json",
                bytes: 1_155_346,
                sha256: "9076840490613047bc9115963ee96b7702018b0d26ba644240bf856efda93118",
            },
        ],
    };

    pub(super) fn benchmark(
        runtime_root: &Path,
        workload: Workload,
        cancelled: &AtomicBool,
    ) -> io::Result<BenchmarkResult> {
        let root = runtime_root.canonicalize()?;
        let executable = installed_executable(&root, &ASSET).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Install Sonafolio's pinned FastFlowLM Whisper runtime before running its pilot.",
            )
        })?;
        verify_runtime_for_execution(&executable, &model_directory(&root), cancelled)?;
        if !probe_device(&executable)?.supports_current_platform() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The installed FastFlowLM runtime did not report a ready AMD XDNA2 NPU.",
            ));
        }

        let model = match workload {
            Workload::Chat => &CHAT,
            Workload::Embeddings => &EMBEDDINGS,
        };
        let model_root = install_model(&root, model, cancelled)?;
        // Test the workloads in separate processes to attribute accelerator activity to
        // the request under test even on devices with few free hardware contexts.
        let arguments = match workload {
            Workload::Chat => vec![model.tag, "--ctx-len", "2048"],
            Workload::Embeddings => vec!["-e", model.tag],
        };
        let started = Instant::now();
        let mut session = Session::start_verified(
            &executable,
            &model_root,
            &arguments,
            Duration::from_secs(180),
            cancelled,
        )?;
        let startup = started.elapsed();
        let started = Instant::now();
        let (quality_passed, used_npu) = session.observe_npu(|port, pid| {
            let send = |endpoint: &str, payload| {
                post_verified(
                    port,
                    pid,
                    endpoint,
                    payload,
                    cancelled,
                    Instant::now() + Duration::from_secs(60),
                )
            };
            match workload {
                Workload::Chat => check_chat(send),
                Workload::Embeddings => check_retrieval(send),
            }
        })?;
        if !used_npu {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FastFlowLM answered without verified process-owned AMD NPU activity.",
            ));
        }
        Ok(BenchmarkResult {
            startup,
            requests: started.elapsed(),
            quality_passed,
        })
    }

    fn install_model(root: &Path, model: &Model, cancelled: &AtomicBool) -> io::Result<PathBuf> {
        let model_root = base_dir(root).join("pilot-models");
        let directory = model_root.join("models").join(model.name);
        fs::create_dir_all(&directory)?;
        if !model_root.symlink_metadata()?.is_dir() || !directory.symlink_metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FastFlowLM pilot model folders must be regular directories.",
            ));
        }
        for attribute in &model.files {
            check_cancelled(cancelled)?;
            let path = directory.join(attribute.name);
            if !path.try_exists()? {
                let url = format!(
                    "https://huggingface.co/FastFlowLM/{}/resolve/{}/{}",
                    model.name, model.revision, attribute.name
                );
                let temporary = download_to_temp(
                    &url,
                    attribute.bytes,
                    attribute.sha256,
                    &directory,
                    cancelled,
                    &AtomicU64::new(0),
                )?;
                temporary.as_file().sync_all()?;
                check_cancelled(cancelled)?;
                match temporary.persist_noclobber(&path) {
                    Ok(_) => {}
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.error),
                }
            }
            if !path.symlink_metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFlowLM pilot requires regular pinned model files.",
                ));
            }
            verify_contents(
                &mut File::open(path)?,
                attribute.bytes,
                attribute.sha256,
                cancelled,
            )?;
        }
        for entry in directory.read_dir()? {
            let name = entry?.file_name();
            if name != ".sonafolio-downloads" && !model.files.iter().any(|file| name == file.name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The FastFlowLM pilot model folder contains an unexpected file.",
                ));
            }
        }
        Ok(model_root)
    }

    pub(in crate::managed_runtime::fastflowlm) fn post_verified(
        port: u16,
        pid: u32,
        endpoint: &str,
        payload: Value,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> io::Result<Value> {
        check_cancelled(cancelled)?;
        let body = serde_json::to_vec(&payload).map_err(io::Error::other)?;
        let mut stream = connect_verified(port, pid, deadline)?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.set_read_timeout(Some(Duration::from_millis(250)))?;
        write!(
            stream,
            "POST {endpoint} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)?;
        let (status, received) = read_http_response(stream, deadline, cancelled)?;
        if status != 200 {
            return Err(io::Error::other(format!(
                "FastFlowLM pilot request returned HTTP {status}."
            )));
        }
        serde_json::from_slice(&received).map_err(io::Error::other)
    }

    fn check_chat(send: impl Fn(&str, Value) -> io::Result<Value>) -> io::Result<bool> {
        let mut passed = true;
        for _ in 0..3 {
            let reply = send(
                "/v1/chat/completions",
                json!({
                    "model": CHAT.tag, "temperature": 0.0, "max_tokens": 64, "think": false,
                    "messages": [{"role": "user", "content": "Meeting note: the group picked the Birch room. What room did the group pick? Answer using just the room name."}],
                }),
            )?;
            passed &= reply["choices"][0]["message"]["content"]
                .as_str()
                .is_some_and(|text| {
                    text.split(|c: char| !c.is_alphabetic())
                        .any(|word| word.eq_ignore_ascii_case("birch"))
                });
        }
        Ok(passed)
    }

    fn check_retrieval(send: impl Fn(&str, Value) -> io::Result<Value>) -> io::Result<bool> {
        let embed = |text, task| {
            let result = send(
                "/v1/embeddings",
                json!({
                    "model": EMBEDDINGS.tag, "dimensions": 768, "input": {"text": text, "task": task},
                }),
            )?;
            let vector: Vec<f64> = serde_json::from_value(result["data"][0]["embedding"].clone())
                .map_err(io::Error::other)?;
            if vector.len() != 768
                || vector.iter().any(|value| !value.is_finite())
                || !vector.iter().any(|value| *value != 0.0)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFlowLM returned an invalid embedding vector.",
                ));
            }
            Ok(vector)
        };
        let query = "What did the group decide about the project delivery date?";
        let initial = embed(query, "query")?;
        let related = embed(
            "The team agreed to deliver the prototype on Friday.",
            "document",
        )?;
        let unrelated = embed("Dolphins communicate with clicks and whistles.", "document")?;
        let repeat = embed(query, "query")?;
        Ok(super::retrieval_passes(
            &initial, &related, &unrelated, &repeat,
        ))
    }
}

#[cfg(any(test, all(any(windows, target_os = "linux"), target_arch = "x86_64")))]
fn retrieval_passes(query: &[f64], related: &[f64], unrelated: &[f64], repeat: &[f64]) -> bool {
    let cosine = |other: &[f64]| {
        let length = |vector: &[f64]| vector.iter().map(|value| value * value).sum::<f64>().sqrt();
        query.iter().zip(other).map(|(a, b)| a * b).sum::<f64>() / (length(query) * length(other))
    };
    cosine(repeat) >= 0.999 && cosine(related) >= cosine(unrelated) + 0.01
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieval_checks_relevance_and_rejects_collapsed_or_unstable_embeddings() {
        assert!(retrieval_passes(&[1., 0.], &[2., 0.], &[0., 1.], &[1., 0.]));
        assert!(!retrieval_passes(
            &[1., 0.],
            &[1., 0.],
            &[1., 0.],
            &[1., 0.]
        ));
        assert!(!retrieval_passes(
            &[1., 0.],
            &[2., 0.],
            &[0., 1.],
            &[0., 1.]
        ));
    }
}
