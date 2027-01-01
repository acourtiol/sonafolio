//! The publisher and the desktop use the same platform recipes. The catalog
//! selects versions but cannot add entry points or new executable families.
use super::*;
use serde::Serialize;
use std::{
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = "runtime-catalog-v1.json";
const EXPIRY_FILE: &str = "runtime-catalog-v1.expiry.json";
const MAX_CATALOG_LIFETIME: u64 = 30 * 24 * 60 * 60;
const CLOCK_SKEW: u64 = 5 * 60;
const KEY: Option<&str> = option_env!("SONAFOLIO_RUNTIME_PUBLIC_KEY");
type Catalog = BTreeMap<String, Record>;

#[derive(Deserialize)]
struct Expiration {
    revision: u64,
    catalog_sha256: String,
    issued_at_unix: u64,
    expires_at_unix: u64,
}

fn validate_expiration(
    metadata: Option<&[u8]>,
    catalog: &[u8],
    revision: u64,
    now: u64,
) -> io::Result<u64> {
    let metadata =
        metadata.ok_or_else(|| invalid("Missing runtime catalog expiration metadata"))?;
    let expiration: Expiration = serde_json::from_slice(metadata)
        .map_err(|_| invalid("Invalid runtime catalog expiration metadata"))?;
    let digest = hex::encode(Sha256::digest(catalog));
    if expiration.revision != revision
        || expiration.catalog_sha256 != digest
        || expiration.issued_at_unix > now.saturating_add(CLOCK_SKEW)
        || expiration.expires_at_unix <= now
        || expiration.expires_at_unix <= expiration.issued_at_unix
        || expiration.expires_at_unix - expiration.issued_at_unix > MAX_CATALOG_LIFETIME
    {
        return Err(invalid(
            "The signed runtime catalog has expired or is invalid",
        ));
    }
    Ok(expiration.expires_at_unix)
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Record {
    pub version: String,
    pub revision: u64,
    pub entry: PathBuf,
    pub assets: Vec<crate::components::Asset>,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    ids: Vec<u64>,
}

pub fn enabled() -> bool {
    KEY.is_some_and(|k| !k.is_empty())
}

fn name(platform: RuntimePlatform, id: &str) -> String {
    format!("{platform:?}/{id}")
}

impl Record {
    pub(crate) fn component(
        version: String,
        revision: u64,
        entry: &str,
        assets: Vec<crate::components::Asset>,
    ) -> Self {
        Self {
            version,
            revision,
            entry: entry.into(),
            assets,
            ids: vec![],
            upstream: None,
        }
    }

    fn from_offer(offer: RuntimeUpdate) -> Self {
        Self {
            version: offer.version,
            revision: offer.revision,
            entry: offer.entry,
            upstream: offer.speaker_sdk_version,
            ids: offer.assets.iter().map(|a| a.id).collect(),
            assets: offer
                .assets
                .iter()
                .map(|a| crate::components::Asset {
                    url: a.url.to_string(),
                    bytes: a.size,
                    sha256: hex::encode(a.sha256),
                })
                .collect(),
        }
    }

    pub(super) fn offer(self, platform: RuntimePlatform, id: &str) -> io::Result<RuntimeUpdate> {
        let spec =
            asset_spec(id, platform).ok_or_else(|| invalid("Unsupported catalog component"))?;
        if self.ids.len() != self.assets.len()
            || Some(&self.entry) != spec.entry_for(&self.version).as_ref()
        {
            return Err(invalid("Unexpected catalog layout"));
        }
        let assets = self
            .assets
            .into_iter()
            .zip(self.ids)
            .map(|(asset, id)| {
                let url = Url::parse(&asset.url).map_err(io::Error::other)?;
                let name = url.path().rsplit('/').next().unwrap_or_default().to_owned();
                let sha256 = hex::decode(asset.sha256)
                    .map_err(io::Error::other)?
                    .try_into()
                    .map_err(|_| invalid("Invalid digest"))?;
                Ok(ArchivePin {
                    url,
                    name,
                    sha256,
                    id,
                    size: asset.bytes,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let update = RuntimeUpdate {
            speaker_sdk_version: self.upstream,
            id: id.into(),
            revision: self.revision,
            version: self.version,
            platform,
            owner: spec.owner,
            repo: spec.repo,
            bytes: assets
                .iter()
                .map(|a| a.size)
                .try_fold(0u64, u64::checked_add)
                .ok_or_else(|| invalid("Invalid asset sizes"))?,
            assets,
            entry: self.entry,
        };
        validate_update(&update)?;
        Ok(update)
    }
}

/// Called by the scheduled release job only. No signing material is needed here.
pub fn resolve(platform: RuntimePlatform) -> io::Result<String> {
    let cancel = AtomicBool::new(false);
    let mut records = Catalog::new();
    for id in github_supported_components(platform)
        .into_iter()
        .chain(["speakers-pack", "speech-openvino", "media-ffmpeg"])
        .collect::<std::collections::BTreeSet<_>>()
    {
        let special = id == "speech-openvino"
            || (id == "media-ffmpeg" && platform == RuntimePlatform::MacosAarch64);
        let result = if special {
            crate::components::resolve_record(platform, id, &cancel)
        } else {
            GithubRuntimeProvider
                .discover_upstream(platform, id, None, &cancel)
                .and_then(|offer| {
                    let Some(offer) = offer else { return Ok(None) };
                    let record = Record::from_offer(offer);
                    record.clone().offer(platform, id)?;
                    Ok(Some(record))
                })
        };
        match result {
            Ok(Some(record)) => {
                records.insert(name(platform, id), record);
            }
            Ok(None) => eprintln!("No matching upstream asset for {platform:?}/{id}"),
            Err(e) => eprintln!("Failed to resolve {platform:?}/{id}: {e}"),
        }
    }
    serde_json::to_string_pretty(&records).map_err(io::Error::other)
}

fn select_catalog(releases: Vec<Release>) -> Option<(u64, Release)> {
    releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            Some((
                r.tag_name
                    .strip_prefix("runtime-catalog-v1-")?
                    .parse::<u64>()
                    .ok()?,
                r,
            ))
        })
        .max_by_key(|(n, _)| *n)
}

fn load(key: &str, cancel: &AtomicBool) -> io::Result<(Catalog, Expiry)> {
    let releases = get_json(
        &format!("{RELEASE_API}/acourtiol/{PACK_REPO}/releases?per_page=30"),
        API_MAX,
        cancel,
    )?;
    let (revision, release) =
        select_catalog(releases).ok_or_else(|| invalid("No published runtime catalog"))?;
    let read = |file: &str| -> io::Result<Vec<u8>> {
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == file)
            .ok_or_else(|| invalid("Missing runtime catalog file"))?;
        if asset.size > 4 << 20 {
            return Err(invalid("Runtime catalog exceeds size limit"));
        }
        let (_, sha256) = asset
            .digest
            .as_deref()
            .and_then(parse_digest)
            .ok_or_else(|| invalid("Missing catalog digest"))?;
        let tag = format!("runtime-catalog-v1-{revision}");
        let url = Url::parse(&format!(
            "https://github.com/acourtiol/{PACK_REPO}/releases/download/{tag}/{file}"
        ))
        .map_err(io::Error::other)?;
        let dest = tempfile::NamedTempFile::new()?.into_temp_path();
        download_asset(
            &ArchivePin {
                name: file.into(),
                id: asset.id,
                url,
                sha256,
                size: asset.size,
            },
            &dest,
            cancel,
        )?;
        fs::read(dest)
    };
    let bytes = read(FILE)?;
    crate::verify_signed_feed(key, FILE, &bytes, &read(&format!("{FILE}.sig"))?)?;
    let expiry = read(EXPIRY_FILE)?;
    crate::verify_signed_feed(
        key,
        EXPIRY_FILE,
        &expiry,
        &read(&format!("{EXPIRY_FILE}.sig"))?,
    )?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let expires_at = validate_expiration(Some(&expiry), &bytes, revision, now)?;
    // UNIX seconds are truncated. Drop one second so cached use cannot cross expiry.
    let remaining = expires_at.saturating_sub(now).saturating_sub(1);
    let monotonic_expiry = Instant::now()
        .checked_add(Duration::from_secs(remaining))
        .ok_or_else(|| invalid("Invalid runtime catalog expiration time"))?;
    Ok((
        serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Expiry {
            monotonic: monotonic_expiry,
            unix: expires_at,
        },
    ))
}

#[derive(Clone, Copy)]
struct Expiry {
    monotonic: Instant,
    unix: u64,
}

impl Expiry {
    fn valid(self, now: Instant, wall: SystemTime) -> bool {
        // Sleep may pause the monotonic clock. Moving the wall clock back must
        // never extend the original lifetime either.
        now < self.monotonic
            && wall
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|t| t.as_secs() < self.unix)
    }
}

static CACHE: Mutex<Option<(Instant, Expiry, Catalog)>> = Mutex::new(None);

fn cache_is_fresh(loaded_at: Instant, expires_at: Expiry, now: Instant) -> bool {
    expires_at.valid(now, SystemTime::now())
        && now.duration_since(loaded_at) <= Duration::from_secs(900)
}

/// Populate the catalog on a worker. UI estimates must never wait for the network.
pub fn prefetch() -> io::Result<()> {
    let Some(platform) = RuntimePlatform::current() else {
        return Ok(());
    };
    lookup(platform, "speech-cpu", &AtomicBool::new(false)).map(|_| ())
}

pub fn cached_bytes(id: &str) -> Option<u64> {
    let id = if id == "speakers" {
        "speakers-pack"
    } else {
        id
    };
    let cache = CACHE.try_lock().ok()?;
    let (_, expires_at, records) = cache.as_ref()?;
    if !expires_at.valid(Instant::now(), SystemTime::now()) {
        return None;
    }
    let record = records.get(&name(RuntimePlatform::current()?, id))?;
    record
        .assets
        .iter()
        .try_fold(0u64, |sum, a| sum.checked_add(a.bytes))
}

pub(crate) fn lookup(
    platform: RuntimePlatform,
    id: &str,
    cancel: &AtomicBool,
) -> io::Result<Record> {
    optional_record(platform, id, cancel)?
        .ok_or_else(|| invalid("Component unavailable in the signed runtime catalog"))
}

pub(super) fn optional_record(
    platform: RuntimePlatform,
    id: &str,
    cancel: &AtomicBool,
) -> io::Result<Option<Record>> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    check_cancelled(cancel)?;
    let now = Instant::now();
    if cache
        .as_ref()
        .is_none_or(|(loaded_at, expires_at, _)| !cache_is_fresh(*loaded_at, *expires_at, now))
    {
        let (records, expires_at) = load(
            KEY.ok_or_else(|| invalid("Missing catalog public key"))?,
            cancel,
        )?;
        *cache = Some((Instant::now(), expires_at, records));
    }
    Ok(cache
        .as_ref()
        .and_then(|(_, _, records)| records.get(&name(platform, id)))
        .cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_expiration_is_bound_to_revision_and_catalog_bytes() {
        let payload = br#"{"test":true}"#;
        let metadata = |revision, digest, issued, expires| {
            serde_json::json!({
                "revision": revision,
                "catalog_sha256": digest,
                "issued_at_unix": issued,
                "expires_at_unix": expires,
            })
            .to_string()
        };
        let digest = hex::encode(Sha256::digest(payload));
        let valid = metadata(4, &digest, 100, 200);
        let wrong_revision = metadata(3, &digest, 100, 200);
        let invalid_digest = "0".repeat(64);
        let wrong_digest = metadata(4, &invalid_digest, 100, 200);
        let too_long = metadata(4, &digest, 100, 100 + MAX_CATALOG_LIFETIME + 1);
        assert!(validate_expiration(None, payload, 4, 150).is_err());
        assert!(validate_expiration(Some(valid.as_bytes()), payload, 4, 150).is_ok());
        assert!(validate_expiration(Some(valid.as_bytes()), payload, 4, 200).is_err());
        assert!(validate_expiration(Some(wrong_revision.as_bytes()), payload, 4, 150).is_err());
        assert!(validate_expiration(Some(wrong_digest.as_bytes()), payload, 4, 150).is_err());
        assert!(validate_expiration(Some(too_long.as_bytes()), payload, 4, 150).is_err());
    }

    #[test]
    fn catalog_cache_expires_at_the_signed_deadline() {
        let loaded_at = Instant::now();
        let deadline = loaded_at + Duration::from_secs(60);
        let expiry = Expiry {
            monotonic: deadline,
            unix: 200,
        };
        assert!(expiry.valid(loaded_at, UNIX_EPOCH + Duration::from_secs(199)));
        assert!(!expiry.valid(loaded_at, UNIX_EPOCH + Duration::from_secs(200)));
        assert!(!expiry.valid(deadline, UNIX_EPOCH + Duration::from_secs(150)));
        let long = Expiry {
            monotonic: loaded_at + Duration::from_secs(3600),
            unix: u64::MAX,
        };
        assert!(cache_is_fresh(loaded_at, long, loaded_at));
        assert!(!cache_is_fresh(
            loaded_at,
            long,
            loaded_at + Duration::from_secs(901)
        ));
    }

    #[test]
    fn only_stable_catalogs_are_eligible() {
        let releases = || {
            [
                (2, false, false),
                (11, false, false),
                (30, true, false),
                (40, false, true),
            ]
            .into_iter()
            .map(|(id, prerelease, draft)| Release {
                id,
                prerelease,
                draft,
                tag_name: format!("runtime-catalog-v1-{id}"),
                assets: vec![],
                body: None,
            })
            .collect()
        };
        assert_eq!(select_catalog(releases()).unwrap().0, 11);
    }

    #[test]
    fn catalog_cannot_substitute_a_helper_or_move_it_to_another_platform() {
        let platform = RuntimePlatform::MacosAarch64;
        let record = Record {
            version: "runtime-speakers-v1-15".into(),
            revision: 15,
            entry: "bin/sonafolio-speaker-helper".into(),
            upstream: None,
            ids: vec![61],
            assets: vec![crate::components::Asset {
                url: concat!(
                    "https://github.com/acourtiol/sonafolio-runtimes/releases/download/",
                    "runtime-speakers-v1-15/sonafolio-speakers-v1-macos-arm64.tar.gz"
                )
                .into(),
                sha256: "ad".repeat(32),
                bytes: 81,
            }],
        };
        let wire = serde_json::to_string(&record).unwrap();
        let recovered: Record = serde_json::from_str(&wire).unwrap();
        assert_eq!(
            recovered.offer(platform, "speakers-pack").unwrap().bytes(),
            81
        );
        assert!(
            record
                .clone()
                .offer(RuntimePlatform::LinuxAarch64, "speakers-pack")
                .is_err()
        );
        assert!(record.clone().offer(platform, "mcp").is_err());
        let mut tampered = record.clone();
        tampered.entry = "../sonafolio-speaker-helper".into();
        assert!(tampered.offer(platform, "speakers-pack").is_err());
        let mut tampered = record;
        tampered.assets[0].url = tampered.assets[0].url.replace("acourtiol", "other");
        assert!(tampered.offer(platform, "speakers-pack").is_err());
    }
}
