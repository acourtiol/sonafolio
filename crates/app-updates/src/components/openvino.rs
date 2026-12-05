use super::{Asset, Component, Recipe, fetch, invalid};
use pep440_rs::{Version, VersionSpecifiers};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::Path,
    sync::atomic::AtomicBool,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const PROJECTS: [&str; 5] = [
    "openvino-genai",
    "openvino-tokenizers",
    "openvino",
    "numpy",
    "openvino-telemetry",
];
const BASE: &str = include_str!("../../../../build/OpenVinoRuntime.json");
const BASE_LINUX: &str = include_str!("../../../../build/OpenVinoRuntimeLinux.json");
const ADAPTER: &str = include_str!("../../../../packaging/openvino/sonafolio_openvino.py");

#[derive(Deserialize)]
struct Baseline {
    python: String,
    version: String,
    revision: u64,
    packages: Vec<Asset>,
}
fn pack(version: String, revision: u64, assets: Vec<Asset>, linux: bool) -> Component {
    Component {
        id: "speech-openvino",
        version,
        revision,
        entry: if linux {
            "python/bin/python3.15"
        } else {
            "python.exe"
        },
        recipe: Recipe::OpenVino(assets),
    }
}
fn baseline_from(text: &str, linux: bool) -> io::Result<Component> {
    let baseline: Baseline = serde_json::from_str(text).map_err(io::Error::other)?;
    Ok(pack(
        format!("{}+python{}", baseline.version, baseline.python),
        baseline.revision,
        baseline.packages,
        linux,
    ))
}
pub(super) fn baseline() -> io::Result<Component> {
    baseline_from(BASE, false)
}
pub(super) fn baseline_linux() -> io::Result<Component> {
    baseline_from(BASE_LINUX, true)
}

#[derive(Deserialize)]
struct Project {
    info: Info,
    urls: Vec<Wheel>,
    #[serde(default)]
    releases: BTreeMap<String, Vec<Wheel>>,
}
#[derive(Deserialize)]
struct Info {
    name: String,
    version: String,
    requires_dist: Option<Vec<String>>,
    requires_python: Option<String>,
}
#[derive(Deserialize)]
struct Wheel {
    filename: String,
    url: String,
    size: u64,
    digests: BTreeMap<String, String>,
    yanked: bool,
    requires_python: Option<String>,
    upload_time_iso_8601: String,
}

fn wheel_matches(filename: &str, name: &str, version: &str, linux: bool) -> bool {
    let suffixes: &[&str] = if linux {
        &[
            "-cp315-cp315-manylinux_2_28_x86_64.whl",
            ".manylinux_2_28_x86_64.whl",
            "-py3-none-manylinux_2_28_x86_64.whl",
            "-py3-none-any.whl",
        ]
    } else {
        &[
            "-cp315-cp315-win_amd64.whl",
            "-cp315-abi3-win_amd64.whl",
            "-py3-none-win_amd64.whl",
            "-py3-none-any.whl",
        ]
    };
    filename.starts_with(&format!("{}-{version}-", name.replace('-', "_")))
        && (!linux
            || (!filename.contains("cp315t")
                && (filename.contains("-cp315-cp315-") || filename.contains("-py3-none-"))))
        && suffixes.iter().any(|suffix| filename.ends_with(suffix))
}

fn compatible_wheel(
    wheel: &Wheel,
    name: &str,
    version: &str,
    python: &Version,
    linux: bool,
) -> bool {
    !wheel.yanked
        && wheel_matches(&wheel.filename, name, version, linux)
        && wheel.requires_python.as_deref().is_none_or(|v| {
            v.parse::<VersionSpecifiers>()
                .is_ok_and(|spec| spec.contains(python))
        })
}

fn dependency(requirement: &str) -> io::Result<Option<(String, VersionSpecifiers)>> {
    let (main, marker) = requirement
        .split_once(';')
        .map_or((requirement, None), |(m, c)| (m, Some(c.trim())));
    if let Some(marker) = marker {
        if marker.strip_prefix("extra == ").is_some_and(|s| {
            s.len() > 2
                && s.starts_with('"')
                && s.ends_with('"')
                && s[1..s.len() - 1]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        }) {
            return Ok(None);
        }
        return Err(invalid(
            "Unsupported condition in upstream OpenVINO dependencies",
        ));
    }
    let split = main
        .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .unwrap_or(main.len());
    let name = main[..split].replace('_', "-").to_ascii_lowercase();
    if !PROJECTS.contains(&name.as_str()) {
        return Err(invalid(
            "The published OpenVINO release requires a new dependency",
        ));
    }
    let specs = main[split..].trim().parse().map_err(io::Error::other)?;
    Ok(Some((name, specs)))
}

fn select_release(
    client: &Client,
    name: &str,
    constraints: &[(String, VersionSpecifiers)],
    python: &Version,
    linux: bool,
    cancel: &AtomicBool,
) -> io::Result<Project> {
    let url = format!("https://pypi.org/pypi/{name}/json");
    let project: Project = fetch::metadata(client, &url, cancel)?;
    let compatible = |text: &str, wheels: &[Wheel]| {
        let version = text.parse::<Version>().ok()?;
        (version.is_stable()
            && constraints
                .iter()
                .filter(|(dependency, _)| dependency == name)
                .all(|(_, spec)| spec.contains(&version))
            && wheels
                .iter()
                .any(|w| compatible_wheel(w, name, text, python, linux)))
        .then_some(version)
    };
    if compatible(&project.info.version, &project.urls).is_some() {
        return Ok(project);
    }
    // Select the highest compatible published wheel when a dependency's latest release
    // has moved past the range supported by Intel's current inference stack.
    let (_, tag) = project
        .releases
        .iter()
        .filter_map(|(tag, wheels)| Some((compatible(tag, wheels)?, tag)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .ok_or_else(|| invalid(format!("No compatible release of {name}")))?;
    let version: Project = fetch::metadata(
        client,
        &format!("https://pypi.org/pypi/{name}/{tag}/json"),
        cancel,
    )?;
    if version.info.version != *tag || compatible(&version.info.version, &version.urls).is_none() {
        return Err(invalid("PyPI release metadata changed during resolution"));
    }
    Ok(version)
}

fn discover_for(cancel: &AtomicBool, linux: bool) -> io::Result<Component> {
    let client = fetch::client()?;
    let baseline_text = if linux { BASE_LINUX } else { BASE };
    let baseline: Baseline = serde_json::from_str(baseline_text).map_err(io::Error::other)?;
    let mut assets = vec![
        baseline
            .packages
            .into_iter()
            .next()
            .ok_or_else(|| invalid("Missing Python baseline"))?,
    ];
    let mut selected = BTreeMap::new();
    let mut deps = Vec::new();
    let mut revision = if linux { baseline.revision } else { 0 };
    let python: Version = baseline.python.parse().map_err(io::Error::other)?;
    for name in PROJECTS {
        let project = select_release(&client, name, &deps, &python, linux, cancel)?;
        let info = project.info;
        let version: Version = info.version.parse().map_err(io::Error::other)?;
        if info.name.to_ascii_lowercase().replace('_', "-") != name
            || !version.is_stable()
            || info
                .requires_python
                .as_deref()
                .map(str::parse::<VersionSpecifiers>)
                .transpose()
                .map_err(io::Error::other)?
                .is_some_and(|spec| !spec.contains(&python))
        {
            return Err(invalid(
                "OpenVINO dependencies do not support the embedded Python version",
            ));
        }
        let wheel = project
            .urls
            .into_iter()
            .find(|w| compatible_wheel(w, name, &info.version, &python, linux))
            .ok_or_else(|| invalid(format!("No compatible wheel for {name}")))?;
        if !wheel
            .url
            .starts_with("https://files.pythonhosted.org/packages/")
            || !wheel.url.ends_with(&format!("/{}", wheel.filename))
        {
            return Err(invalid("Unexpected PyPI wheel location"));
        }
        let stamp = OffsetDateTime::parse(&wheel.upload_time_iso_8601, &Rfc3339)
            .map_err(io::Error::other)?
            .unix_timestamp();
        revision = revision.max(u64::try_from(stamp).map_err(io::Error::other)?);
        assets.push(Asset {
            url: wheel.url,
            bytes: wheel.size,
            sha256: wheel
                .digests
                .get("sha256")
                .cloned()
                .ok_or_else(|| invalid("Missing PyPI SHA-256"))?,
        });
        selected.insert(name, version);
        for requirement in info.requires_dist.unwrap_or_default() {
            if let Some(dep) = dependency(&requirement)? {
                deps.push(dep);
            }
        }
    }
    if deps.iter().any(|(name, spec)| {
        selected
            .get(name.as_str())
            .is_none_or(|v| !spec.contains(v))
    }) {
        return Err(invalid(
            "PyPI currently offers incompatible OpenVINO dependencies",
        ));
    }
    let genai = &selected["openvino-genai"];
    if genai < &baseline.version.parse().map_err(io::Error::other)? {
        return Err(invalid("Upstream version predates the qualified baseline"));
    }
    Ok(pack(
        format!("{}+python{}", genai, baseline.python),
        revision,
        assets,
        linux,
    ))
}
pub(super) fn discover(cancel: &AtomicBool) -> io::Result<Component> {
    discover_for(cancel, false)
}
pub(super) fn discover_linux(cancel: &AtomicBool) -> io::Result<Component> {
    discover_for(cancel, true)
}

fn safe_member(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|segment| {
            let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.ends_with(['.', ' '])
                && !matches!(
                    stem.as_str(),
                    "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit())
        })
}

pub(super) fn prepare(
    client: &Client,
    stage: &Path,
    assets: &[Asset],
    cancel: &AtomicBool,
) -> io::Result<()> {
    let download_dir = tempfile::tempdir_in(stage)?;
    let mut expanded = 0u64;
    let mut seen = HashSet::new();
    let mut python_links = Vec::new();
    let linux = assets
        .first()
        .is_some_and(|asset| asset.url.ends_with(".tar.gz"));
    let mut python_pth = None;
    for (i, asset) in assets.iter().enumerate() {
        let archive = download_dir.path().join(i.to_string());
        fetch::download(client, asset, &archive, cancel)?;
        if i == 0 && asset.url.ends_with(".tar.gz") {
            let decoder = flate2::read::GzDecoder::new(fs::File::open(archive)?);
            let mut tar = tar::Archive::new(decoder);
            for entry in tar.entries()? {
                fetch::check(cancel)?;
                let mut item = entry?;
                let path = item.path()?.into_owned();
                let name = path
                    .to_str()
                    .ok_or_else(|| invalid("Non-UTF-8 Python archive path"))?
                    .trim_end_matches('/')
                    .to_owned();
                if !safe_member(&name) {
                    return Err(invalid("Unsafe Python archive member"));
                }
                let entry_type = item.header().entry_type();
                if entry_type.is_symlink() {
                    let target = item
                        .link_name()?
                        .ok_or_else(|| invalid("Python archive symlink has no target"))?;
                    let mut depth = path.parent().map_or(0, |parent| {
                        parent
                            .components()
                            .filter(|part| matches!(part, std::path::Component::Normal(_)))
                            .count()
                    });
                    let escapes = target.is_absolute()
                        || target.components().any(|part| match part {
                            std::path::Component::Normal(_) => {
                                depth += 1;
                                false
                            }
                            std::path::Component::CurDir => false,
                            std::path::Component::ParentDir if depth > 0 => {
                                depth -= 1;
                                false
                            }
                            std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_) => true,
                        });
                    if escapes {
                        return Err(invalid("Unsafe Python archive symlink"));
                    }
                    let mut resolved = path.parent().unwrap_or_else(|| Path::new("")).to_owned();
                    for part in target.components() {
                        match part {
                            std::path::Component::Normal(segment) => resolved.push(segment),
                            std::path::Component::CurDir => {}
                            std::path::Component::ParentDir => {
                                if !resolved.pop() {
                                    return Err(invalid("Unsafe Python archive symlink"));
                                }
                            }
                            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                                return Err(invalid("Unsafe Python archive symlink"));
                            }
                        }
                    }
                    python_links.push((stage.join(path), stage.join(resolved)));
                } else if !(entry_type.is_file() || entry_type.is_dir()) {
                    return Err(invalid("Unsupported Python archive member type"));
                }
                let key = if linux {
                    name.clone()
                } else {
                    name.to_ascii_lowercase()
                };
                if !seen.insert(key) {
                    return Err(invalid("Duplicate Python archive member"));
                }
                let size = item.size();
                expanded = expanded
                    .checked_add(size)
                    .ok_or_else(|| invalid("Archive size overflow"))?;
                if expanded > 1536 * 1024 * 1024 {
                    return Err(invalid("OpenVINO runtime exceeds the installed size limit"));
                }
                if !entry_type.is_symlink() && !item.unpack_in(stage)? {
                    return Err(invalid("Unsafe Python archive member"));
                }
            }
            continue;
        }
        let mut zip = zip::ZipArchive::new(fs::File::open(archive)?)?;
        if zip.len() > 75_000 {
            return Err(invalid("Too many runtime archive members"));
        }
        for index in 0..zip.len() {
            fetch::check(cancel)?;
            let mut item = zip.by_index(index)?;
            let name = item.name()?.trim_end_matches('/').to_owned();
            if !safe_member(&name) || item.is_symlink() {
                return Err(invalid("Unsafe wheel or interpreter archive member"));
            }
            if item.is_dir() {
                continue;
            }
            if !linux
                && i == 0
                && name.starts_with("python")
                && name.ends_with("._pth")
                && python_pth.replace(name.clone()).is_some()
            {
                return Err(invalid(
                    "The embedded interpreter contains multiple path files",
                ));
            }
            let relative = if !linux && i == 0 {
                name
            } else if linux {
                "python/lib/python3.15/site-packages/".to_owned() + &name
            } else {
                format!("packages/{name}")
            };
            let key = if linux {
                relative.clone()
            } else {
                relative.to_ascii_lowercase()
            };
            if !seen.insert(key) {
                return Err(invalid("Duplicate file in runtime archives"));
            }
            let size = item.size();
            expanded = expanded
                .checked_add(size)
                .ok_or_else(|| invalid("Archive size overflow"))?;
            if expanded > 1536 * 1024 * 1024 {
                return Err(invalid("OpenVINO runtime exceeds the installed size limit"));
            }
            fetch::copy_item(&mut item, &stage.join(relative), size, cancel)?;
        }
    }
    for (link, source) in python_links {
        let metadata = fs::symlink_metadata(&source)?;
        if !metadata.file_type().is_file() {
            return Err(invalid("Python archive link target is not a regular file"));
        }
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&source, &link)?;
        fs::set_permissions(&link, metadata.permissions())?;
    }
    if linux {
        if !stage.join("python/bin/python3.15").is_file() {
            return Err(invalid("The standalone Linux interpreter is incomplete"));
        }
    } else {
        let python_pth =
            python_pth.ok_or_else(|| invalid("The embedded interpreter has no path file"))?;
        let zip_name = python_pth
            .strip_suffix("._pth")
            .expect("validated path suffix");
        fs::write(
            stage.join(&python_pth),
            format!("{zip_name}.zip\n.\npackages\n"),
        )?;
    }
    let adapter = if linux {
        stage.join("python/bin/sonafolio_openvino.py")
    } else {
        stage.join("sonafolio_openvino.py")
    };
    fs::write(adapter, ADAPTER)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compatible_wheels_and_dependencies_only() {
        assert!(wheel_matches(
            "openvino-2026.5.0-23836-cp315-cp315-win_amd64.whl",
            "openvino",
            "2026.5.0",
            false
        ));
        assert!(!wheel_matches(
            "openvino-2026.5.0-23836-cp315-cp315t-win_amd64.whl",
            "openvino",
            "2026.5.0",
            false
        ));
        assert!(!wheel_matches(
            "openvino-2026.5.0-23836-cp314-cp314-win_amd64.whl",
            "openvino",
            "2026.5.0",
            false
        ));
        assert!(wheel_matches(
            "openvino-2026.5.0-23836-cp315-cp315-manylinux_2_28_x86_64.whl",
            "openvino",
            "2026.5.0",
            true
        ));
        assert!(wheel_matches(
            "numpy-2.5.5-cp315-cp315-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
            "numpy",
            "2.5.5",
            true
        ));
        assert!(!wheel_matches(
            "openvino-2026.5.0-23836-cp315-cp315-win_amd64.whl",
            "openvino",
            "2026.5.0",
            true
        ));
        assert!(
            dependency("torch>=2; extra == \"export\"")
                .unwrap()
                .is_none()
        );
        assert!(dependency("unqualified>=2").is_err());
        assert!(dependency("numpy; python_version < '3.16'").is_err());
        assert!(
            dependency("openvino_tokenizers~=2026.5.0.0.dev")
                .unwrap()
                .unwrap()
                .1
                .contains(&"2026.5.0.0".parse().unwrap())
        );
        for name in ["../dll", "COM1.py", "C:/dll", "a\\b", "foo/.", "a//b"] {
            assert!(!safe_member(name));
        }
    }
}
