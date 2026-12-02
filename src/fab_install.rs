use crate::fab::{self, FAB_HOST, FabSession};
use crate::fab_manifest::{ChunkInfo, Manifest, ManifestFile, Sha1Hash, decode_chunk};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DOWNLOAD_THREADS: usize = 8;
const CHUNK_ATTEMPTS: usize = 3;
const MAX_MANIFEST_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CHUNK_BYTES: u64 = 64 * 1024 * 1024;
const CONTENT_PREFIX: &str = "Content";
const PLUGINS_DIRECTORY: &str = "Plugins";
const PLUGIN_DESCRIPTOR_EXTENSION: &str = ".uplugin";
const STAGING_DIRECTORY: &str = "UnrealHubFabDownload";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const CONFLICT_SAMPLE_SIZE: usize = 3;
const USER_AGENT: &str = concat!("UnrealHub/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    AssetPack,
    Plugin,
}

#[derive(Clone)]
pub struct InstallRequest {
    pub kind: InstallKind,
    pub session: FabSession,
    pub asset_id: String,
    pub namespace: String,
    pub artifact_id: String,
    pub project_dir: PathBuf,
    pub overwrite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStage {
    Preparing,
    Downloading,
    Verifying,
    Moving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallProgress {
    pub stage: InstallStage,
    pub done: u64,
    pub total: u64,
}

impl InstallProgress {
    pub fn preparing() -> Self {
        Self {
            stage: InstallStage::Preparing,
            done: 0,
            total: 0,
        }
    }

    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed { file_count: usize, total_bytes: u64 },
    Conflicts(Conflict),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    Files {
        existing: usize,
        sample: Vec<String>,
    },
    PluginFolder {
        folder: String,
    },
}

#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactManifestResponse {
    #[serde(default)]
    download_info: Vec<DownloadInfo>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadInfo {
    #[serde(default)]
    manifest_hash: Option<String>,
    #[serde(default)]
    distribution_points: Vec<DistributionPoint>,
    #[serde(default)]
    distribution_point_base_urls: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DistributionPoint {
    manifest_url: String,
}

fn download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_body(Some(Duration::from_secs(120)))
        .user_agent(USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into()
}

fn parse_download_info(body: &str) -> Result<DownloadInfo> {
    let response: ArtifactManifestResponse =
        serde_json::from_str(body).context("Fab download information is not valid JSON")?;
    response
        .download_info
        .into_iter()
        .find(|info| !info.distribution_points.is_empty())
        .ok_or_else(|| {
            tr_anyhow!(
                "Fab이 내려받을 위치를 알려주지 않았습니다",
                "Fab returned no download location"
            )
        })
}

fn request_download_info(session: &FabSession, request: &InstallRequest) -> Result<DownloadInfo> {
    ensure!(
        request
            .artifact_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character)),
        "Invalid artifact id"
    );
    let body = serde_json::json!({
        "item_id": request.asset_id,
        "namespace": request.namespace,
        "platform": "Windows",
    })
    .to_string();
    let mut response = fab::agent()
        .post(format!(
            "{FAB_HOST}/e/artifacts/{}/manifest",
            request.artifact_id
        ))
        .header("Authorization", fab::bearer(session))
        .header("Content-Type", "application/json")
        .send(body.as_str())
        .context(tr!(
            "Fab 서버에 연결하지 못했습니다",
            "Cannot reach the Fab server"
        ))?;
    let status = response.status();
    let body = fab::read_body(&mut response)?;
    match status.as_u16() {
        200 => parse_download_info(&body),
        401 => Err(fab::SessionExpired.into()),
        403 => Err(tr_anyhow!(
            "Fab이 이 에셋의 다운로드를 거부했습니다. 잠시 뒤 다시 시도하세요.",
            "Fab refused to download this asset. Try again shortly."
        )),
        code => {
            log::warn!("Fab artifact manifest request failed with HTTP {code}: {body}");
            Err(tr_anyhow!(
                "다운로드 정보를 받지 못했습니다 (HTTP {code})",
                "Failed to get download information (HTTP {code})"
            ))
        }
    }
}

fn fetch_bytes(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut response = agent.get(url).call()?;
    let status = response.status();
    if !status.is_success() {
        bail!("HTTP {}", status.as_u16());
    }
    Ok(response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()?)
}

fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn download_manifest(agent: &ureq::Agent, info: &DownloadInfo) -> Result<Manifest> {
    let mut last_error = anyhow!("no distribution point");
    for point in &info.distribution_points {
        let bytes = match fetch_bytes(agent, &point.manifest_url, MAX_MANIFEST_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!("Manifest download failed from one distribution point: {error:#}");
                last_error = error;
                continue;
            }
        };
        if let Some(expected) = info.manifest_hash.as_deref()
            && !expected.eq_ignore_ascii_case(&sha1_hex(&bytes))
        {
            last_error = anyhow!("Manifest checksum does not match");
            continue;
        }
        return Manifest::parse(&bytes);
    }
    Err(last_error.context(tr!(
        "에셋 매니페스트를 내려받지 못했습니다",
        "Failed to download the asset manifest"
    )))
}

fn safe_relative_path<'a>(
    base: PathBuf,
    parts: impl IntoIterator<Item = &'a str>,
) -> Option<PathBuf> {
    let mut path = base;
    let mut has_file = false;
    for part in parts {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        path.push(part);
        has_file = true;
    }
    let normal = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (has_file && normal).then_some(path)
}

fn manifest_parts(name: &str) -> std::str::Split<'_, [char; 2]> {
    name.split(['/', '\\'])
}

pub fn content_relative_path(name: &str) -> Option<PathBuf> {
    let mut parts = manifest_parts(name);
    if parts.next()? != CONTENT_PREFIX {
        return None;
    }
    safe_relative_path(PathBuf::from(CONTENT_PREFIX), parts)
}

struct PlannedFile<'a> {
    file: &'a ManifestFile,
    relative: PathBuf,
}

struct InstallPlan<'a> {
    files: Vec<PlannedFile<'a>>,
    plugin_folder: Option<PathBuf>,
}

fn plan_asset_pack(manifest: &Manifest) -> Result<InstallPlan<'_>> {
    let files: Vec<PlannedFile<'_>> = manifest
        .files
        .iter()
        .filter(|file| !file.is_symlink)
        .filter_map(|file| {
            Some(PlannedFile {
                relative: content_relative_path(&file.name)?,
                file,
            })
        })
        .collect();
    if files.is_empty() {
        return Err(tr_anyhow!(
            "이 에셋에는 프로젝트에 추가할 Content 폴더가 없습니다",
            "This asset has no Content folder to add to a project"
        ));
    }
    Ok(InstallPlan {
        files,
        plugin_folder: None,
    })
}

fn is_valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
}

fn plan_plugin(manifest: &Manifest) -> Result<InstallPlan<'_>> {
    let descriptor = manifest
        .files
        .iter()
        .filter(|file| !file.is_symlink)
        .filter(|file| {
            file.name
                .to_ascii_lowercase()
                .ends_with(PLUGIN_DESCRIPTOR_EXTENSION)
        })
        .min_by_key(|file| manifest_parts(&file.name).count())
        .ok_or_else(|| {
            tr_anyhow!(
                "이 에셋에서 플러그인(.uplugin)을 찾을 수 없습니다",
                "No plugin (.uplugin) was found in this asset"
            )
        })?;
    let mut descriptor_parts: Vec<&str> = manifest_parts(&descriptor.name).collect();
    let descriptor_file = descriptor_parts.pop().unwrap_or_default();
    let plugin_name = descriptor_file
        .get(
            ..descriptor_file
                .len()
                .saturating_sub(PLUGIN_DESCRIPTOR_EXTENSION.len()),
        )
        .unwrap_or_default();
    if !is_valid_plugin_name(plugin_name) {
        return Err(tr_anyhow!(
            "플러그인 이름을 사용할 수 없습니다: {plugin_name}",
            "The plugin name cannot be used: {plugin_name}"
        ));
    }
    let plugin_folder = PathBuf::from(PLUGINS_DIRECTORY).join(plugin_name);
    let files: Vec<PlannedFile<'_>> = manifest
        .files
        .iter()
        .filter(|file| !file.is_symlink)
        .filter_map(|file| {
            let mut parts = manifest_parts(&file.name);
            for expected in &descriptor_parts {
                if parts.next()? != *expected {
                    return None;
                }
            }
            Some(PlannedFile {
                relative: safe_relative_path(plugin_folder.clone(), parts)?,
                file,
            })
        })
        .collect();
    Ok(InstallPlan {
        files,
        plugin_folder: Some(plugin_folder),
    })
}

fn plan_install(manifest: &Manifest, kind: InstallKind) -> Result<InstallPlan<'_>> {
    match kind {
        InstallKind::AssetPack => plan_asset_pack(manifest),
        InstallKind::Plugin => plan_plugin(manifest),
    }
}

fn find_conflict(plan: &InstallPlan<'_>, project_dir: &Path) -> Option<Conflict> {
    if let Some(folder) = &plan.plugin_folder {
        return project_dir
            .join(folder)
            .exists()
            .then(|| Conflict::PluginFolder {
                folder: folder.to_string_lossy().replace('\\', "/"),
            });
    }
    let existing: Vec<&PlannedFile<'_>> = plan
        .files
        .iter()
        .filter(|planned| project_dir.join(&planned.relative).exists())
        .collect();
    (!existing.is_empty()).then(|| Conflict::Files {
        existing: existing.len(),
        sample: existing
            .iter()
            .take(CONFLICT_SAMPLE_SIZE)
            .map(|planned| planned.file.name.clone())
            .collect(),
    })
}

struct ChunkWrite {
    file_index: usize,
    file_offset: u64,
    chunk_offset: usize,
    size: usize,
}

struct ChunkJob<'a> {
    chunk: &'a ChunkInfo,
    writes: Vec<ChunkWrite>,
}

fn chunk_jobs<'a>(manifest: &'a Manifest, files: &[PlannedFile<'_>]) -> Result<Vec<ChunkJob<'a>>> {
    let mut jobs: Vec<ChunkJob<'a>> = Vec::new();
    let mut job_index: HashMap<&str, usize> = HashMap::new();
    for (file_index, planned) in files.iter().enumerate() {
        let mut file_offset = 0u64;
        for part in &planned.file.parts {
            let chunk = manifest
                .chunks
                .get(&part.guid)
                .with_context(|| format!("Manifest is missing chunk {}", part.guid))?;
            let index = *job_index.entry(chunk.guid.as_str()).or_insert_with(|| {
                jobs.push(ChunkJob {
                    chunk,
                    writes: Vec::new(),
                });
                jobs.len() - 1
            });
            let job = jobs
                .get_mut(index)
                .context("Chunk job index is out of range")?;
            job.writes.push(ChunkWrite {
                file_index,
                file_offset,
                chunk_offset: usize::try_from(part.offset)?,
                size: usize::try_from(part.size)?,
            });
            file_offset += u64::from(part.size);
        }
    }
    Ok(jobs)
}

struct StagingDirectory {
    path: PathBuf,
}

impl StagingDirectory {
    fn create(project_dir: &Path) -> Result<Self> {
        let path = project_dir
            .join("Saved")
            .join(STAGING_DIRECTORY)
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&path).with_context(|| {
            trf!(
                "임시 폴더를 만들 수 없습니다: {}",
                "Cannot create the temporary folder: {}",
                path.display()
            )
        })?;
        Ok(Self { path })
    }

    fn file_path(&self, index: usize) -> PathBuf {
        self.path.join(format!("{index}.part"))
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            log::warn!(
                "Cannot remove the Fab staging folder {}: {error}",
                self.path.display()
            );
        }
        if let Some(parent) = self.path.parent()
            && std::fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
            && let Err(error) = std::fs::remove_dir(parent)
        {
            log::debug!("Cannot remove {}: {error}", parent.display());
        }
    }
}

struct ProgressReporter<'a> {
    report: &'a (dyn Fn(InstallProgress) + Sync),
    last_sent: Mutex<Option<Instant>>,
}

impl<'a> ProgressReporter<'a> {
    fn new(report: &'a (dyn Fn(InstallProgress) + Sync)) -> Self {
        Self {
            report,
            last_sent: Mutex::new(None),
        }
    }

    fn send(&self, progress: InstallProgress, force: bool) {
        let Ok(mut last_sent) = self.last_sent.lock() else {
            return;
        };
        let now = Instant::now();
        let due = last_sent.is_none_or(|sent| now.duration_since(sent) >= PROGRESS_INTERVAL);
        if force || due {
            *last_sent = Some(now);
            (self.report)(progress);
        }
    }
}

fn fetch_chunk(
    agent: &ureq::Agent,
    manifest: &Manifest,
    base_urls: &[String],
    chunk: &ChunkInfo,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, u64)> {
    let mut last_error = anyhow!("no base url");
    for attempt in 0..CHUNK_ATTEMPTS {
        for base_url in base_urls {
            check_cancel(cancel)?;
            let url = manifest.chunk_url(base_url, chunk);
            let result = fetch_bytes(agent, &url, MAX_CHUNK_BYTES).and_then(|bytes| {
                let downloaded = u64::try_from(bytes.len())?;
                let data = decode_chunk(&bytes)?;
                if let Some(expected) = chunk.sha1 {
                    ensure!(
                        Sha1::digest(&data).as_slice() == expected,
                        "Chunk checksum does not match"
                    );
                }
                Ok((data, downloaded))
            });
            match result {
                Ok(downloaded) => return Ok(downloaded),
                Err(error) => {
                    log::warn!(
                        "Chunk {} attempt {} failed: {error:#}",
                        chunk.guid,
                        attempt + 1
                    );
                    last_error = error;
                }
            }
        }
    }
    Err(last_error.context(tr!(
        "에셋 데이터를 내려받지 못했습니다",
        "Failed to download asset data"
    )))
}

fn write_chunk(staging: &StagingDirectory, job: &ChunkJob<'_>, data: &[u8]) -> Result<()> {
    for write in &job.writes {
        let slice = data
            .get(write.chunk_offset..)
            .and_then(|rest| rest.get(..write.size))
            .with_context(|| {
                format!("Chunk {} is shorter than the manifest says", job.chunk.guid)
            })?;
        let path = staging.file_path(write.file_index);
        let mut file = OpenOptions::new()
            .write(true)
            .open(&path)
            .with_context(|| format!("Cannot open {}", path.display()))?;
        file.seek(SeekFrom::Start(write.file_offset))?;
        file.write_all(slice)
            .with_context(|| format!("Cannot write {}", path.display()))?;
    }
    Ok(())
}

fn download_chunks(
    manifest: &Manifest,
    base_urls: &[String],
    jobs: &[ChunkJob<'_>],
    staging: &StagingDirectory,
    cancel: &AtomicBool,
    reporter: &ProgressReporter<'_>,
) -> Result<()> {
    let total: u64 = jobs.iter().map(|job| job.chunk.download_size).sum();
    let downloaded = AtomicU64::new(0);
    let next_job = AtomicU64::new(0);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let agent = download_agent();
    let worker_count = DOWNLOAD_THREADS.min(jobs.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    if failed.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next_job.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = usize::try_from(index)
                        .ok()
                        .and_then(|index| jobs.get(index))
                    else {
                        return;
                    };
                    let result = fetch_chunk(&agent, manifest, base_urls, job.chunk, cancel)
                        .and_then(|(data, size)| {
                            write_chunk(staging, job, &data)?;
                            Ok(size)
                        });
                    match result {
                        Ok(size) => {
                            let done = downloaded.fetch_add(size, Ordering::Relaxed) + size;
                            reporter.send(
                                InstallProgress {
                                    stage: InstallStage::Downloading,
                                    done,
                                    total: total.max(done),
                                },
                                false,
                            );
                        }
                        Err(error) => {
                            failed.store(true, Ordering::Relaxed);
                            if let Ok(mut slot) = first_error.lock()
                                && slot.is_none()
                            {
                                *slot = Some(error);
                            }
                            return;
                        }
                    }
                }
            });
        }
    });
    check_cancel(cancel)?;
    let error = first_error
        .into_inner()
        .map_err(|_| anyhow!("Download worker state is poisoned"))?;
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn file_sha1(path: &Path, cancel: &AtomicBool) -> Result<Sha1Hash> {
    let mut file = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut buffer)?;
        let Some(filled) = buffer.get(..read) else {
            bail!("Read past the buffer");
        };
        if filled.is_empty() {
            break;
        }
        hasher.update(filled);
    }
    Ok(hasher.finalize().into())
}

fn install_files(
    manifest: &Manifest,
    base_urls: &[String],
    plan: &InstallPlan<'_>,
    project_dir: &Path,
    cancel: &AtomicBool,
    reporter: &ProgressReporter<'_>,
) -> Result<u64> {
    let files = plan.files.as_slice();
    let staging = StagingDirectory::create(project_dir)?;
    for (index, planned) in files.iter().enumerate() {
        let path = staging.file_path(index);
        let file =
            File::create(&path).with_context(|| format!("Cannot create {}", path.display()))?;
        file.set_len(planned.file.size())
            .with_context(|| format!("Cannot allocate {}", path.display()))?;
    }
    let jobs = chunk_jobs(manifest, files)?;
    download_chunks(manifest, base_urls, &jobs, &staging, cancel, reporter)?;

    let file_count = u64::try_from(files.len())?;
    for (index, planned) in files.iter().enumerate() {
        reporter.send(
            InstallProgress {
                stage: InstallStage::Verifying,
                done: u64::try_from(index)?,
                total: file_count,
            },
            false,
        );
        if file_sha1(&staging.file_path(index), cancel)? != planned.file.sha1 {
            return Err(tr_anyhow!(
                "내려받은 파일이 손상되었습니다: {}",
                "A downloaded file is corrupted: {}",
                planned.file.name
            ));
        }
    }

    check_cancel(cancel)?;
    if let Some(folder) = &plan.plugin_folder {
        let existing = project_dir.join(folder);
        if existing.exists() {
            crate::projects::delete_paths(&[existing], crate::projects::DeleteMode::Trash)?;
        }
    }
    for (index, planned) in files.iter().enumerate() {
        reporter.send(
            InstallProgress {
                stage: InstallStage::Moving,
                done: u64::try_from(index)?,
                total: file_count,
            },
            false,
        );
        let target = project_dir.join(&planned.relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Cannot create {}", parent.display()))?;
        }
        if target.exists() {
            std::fs::remove_file(&target)
                .with_context(|| format!("Cannot replace {}", target.display()))?;
        }
        std::fs::rename(staging.file_path(index), &target)
            .with_context(|| format!("Cannot move a file into {}", target.display()))?;
    }
    Ok(files.iter().map(|planned| planned.file.size()).sum())
}

fn run_install(
    data_dir: &Path,
    request: InstallRequest,
    cancel: &AtomicBool,
    reporter: &ProgressReporter<'_>,
) -> Result<InstallOutcome> {
    reporter.send(InstallProgress::preparing(), true);
    ensure!(
        request.project_dir.is_dir(),
        tr!(
            "프로젝트 폴더를 찾을 수 없습니다",
            "The project folder cannot be found"
        )
    );
    let session = fab::fresh_session(data_dir, request.session.clone())?;
    let info = request_download_info(&session, &request)?;
    check_cancel(cancel)?;
    let agent = download_agent();
    let manifest = download_manifest(&agent, &info)?;
    check_cancel(cancel)?;
    let plan = plan_install(&manifest, request.kind)?;
    if !request.overwrite
        && let Some(conflict) = find_conflict(&plan, &request.project_dir)
    {
        return Ok(InstallOutcome::Conflicts(conflict));
    }
    let base_urls: Vec<String> = if info.distribution_point_base_urls.is_empty() {
        info.distribution_points
            .iter()
            .filter_map(|point| {
                let without_query = point.manifest_url.split('?').next()?;
                let (base, _) = without_query.rsplit_once('/')?;
                Some(base.to_string())
            })
            .collect()
    } else {
        info.distribution_point_base_urls.clone()
    };
    let total_bytes = install_files(
        &manifest,
        &base_urls,
        &plan,
        &request.project_dir,
        cancel,
        reporter,
    )?;
    Ok(InstallOutcome::Installed {
        file_count: plan.files.len(),
        total_bytes,
    })
}

pub fn install(
    data_dir: &Path,
    request: InstallRequest,
    cancel: &AtomicBool,
    report: &(dyn Fn(InstallProgress) + Sync),
) -> Result<InstallOutcome> {
    let reporter = ProgressReporter::new(report);
    match run_install(data_dir, request, cancel, &reporter) {
        Err(error) if error.downcast_ref::<Cancelled>().is_some() => Ok(InstallOutcome::Cancelled),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON_MANIFEST: &[u8] = include_bytes!("../tests/fixtures/fab/manifest.json");
    const COMPRESSED_CHUNK: &[u8] = include_bytes!("../tests/fixtures/fab/chunk_compressed.chunk");
    const PLAIN_CHUNK: &[u8] = include_bytes!("../tests/fixtures/fab/chunk_plain.chunk");

    #[test]
    fn accepts_only_safe_content_paths() {
        assert_eq!(
            content_relative_path("Content/Pack/Mesh.uasset"),
            Some(PathBuf::from("Content").join("Pack").join("Mesh.uasset"))
        );
        assert_eq!(
            content_relative_path("Content\\Pack\\Sub Dir\\텍스처.uasset"),
            Some(
                PathBuf::from("Content")
                    .join("Pack")
                    .join("Sub Dir")
                    .join("텍스처.uasset")
            )
        );
        for rejected in [
            "Pack.png",
            "Config/DefaultEngine.ini",
            "Content",
            "Content/",
            "Content/../Secrets.txt",
            "Content/Pack/../../Escape.uasset",
            "Content//Pack.uasset",
            "Content/C:/Windows/evil.dll",
            "/Content/Pack.uasset",
            "content/Pack.uasset",
        ] {
            assert_eq!(content_relative_path(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn plans_content_files_and_chunk_writes() {
        let manifest = Manifest::parse(JSON_MANIFEST).unwrap();
        let files = plan_asset_pack(&manifest).unwrap().files;
        let names: Vec<&str> = files
            .iter()
            .map(|planned| planned.file.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "Content/Pack/Mesh.uasset",
                "Content/Pack/Sub Dir/텍스처.uasset",
                "Content/Pack/Empty.uasset"
            ]
        );
        let jobs = chunk_jobs(&manifest, &files).unwrap();
        assert_eq!(jobs.len(), 2);
        let compressed = jobs
            .iter()
            .find(|job| job.chunk.guid == "0123456789ABCDEF0123456789ABCDEF")
            .unwrap();
        assert_eq!(compressed.writes.len(), 2);
        let plain = jobs
            .iter()
            .find(|job| job.chunk.guid == "FEDCBA9876543210FEDCBA9876543210")
            .unwrap();
        assert_eq!(plain.writes.len(), 1);
        assert_eq!(plain.writes[0].file_offset, 2900);
    }

    #[test]
    fn assembles_staged_files_from_chunks() {
        let manifest = Manifest::parse(JSON_MANIFEST).unwrap();
        let files = plan_asset_pack(&manifest).unwrap().files;
        let jobs = chunk_jobs(&manifest, &files).unwrap();
        let project = tempfile::tempdir().unwrap();
        let staging = StagingDirectory::create(project.path()).unwrap();
        for (index, planned) in files.iter().enumerate() {
            File::create(staging.file_path(index))
                .unwrap()
                .set_len(planned.file.size())
                .unwrap();
        }
        for job in &jobs {
            let raw = if job.chunk.guid.starts_with("0123") {
                COMPRESSED_CHUNK
            } else {
                PLAIN_CHUNK
            };
            write_chunk(&staging, job, &decode_chunk(raw).unwrap()).unwrap();
        }
        let cancel = AtomicBool::new(false);
        for (index, planned) in files.iter().enumerate() {
            assert_eq!(
                file_sha1(&staging.file_path(index), &cancel).unwrap(),
                planned.file.sha1,
                "{}",
                planned.file.name
            );
        }
        let staging_path = staging.path.clone();
        drop(staging);
        assert!(!staging_path.exists());
        assert!(
            !project
                .path()
                .join("Saved")
                .join(STAGING_DIRECTORY)
                .exists()
        );
    }

    #[test]
    fn picks_first_download_info_with_distribution_points() {
        let body = r#"{"downloadInfo":[
            {"type":"manifest","distributionPoints":[],"distributionPointBaseUrls":[]},
            {"type":"manifest","manifestHash":"abc","distributionPoints":[{"manifestUrl":"https://cdn.example/CloudDir/A.manifest?sig=1","signatureExpiration":"2026-01-01T00:00:00Z"}],"distributionPointBaseUrls":["https://cdn.example/CloudDir"]}
        ]}"#;
        let info = parse_download_info(body).unwrap();
        assert_eq!(info.manifest_hash.as_deref(), Some("abc"));
        assert_eq!(
            info.distribution_point_base_urls,
            ["https://cdn.example/CloudDir"]
        );
        assert!(parse_download_info(r#"{"downloadInfo":[]}"#).is_err());
    }

    #[test]
    fn reports_progress_fraction() {
        assert_eq!(InstallProgress::preparing().fraction(), None);
        let half = InstallProgress {
            stage: InstallStage::Downloading,
            done: 5,
            total: 10,
        };
        assert_eq!(half.fraction(), Some(0.5));
    }

    fn manifest_with(names: &[&str]) -> Manifest {
        Manifest {
            feature_level: 21,
            chunks: std::collections::HashMap::new(),
            files: names
                .iter()
                .map(|name| ManifestFile {
                    name: (*name).to_string(),
                    sha1: [0; 20],
                    parts: Vec::new(),
                    is_symlink: false,
                })
                .collect(),
        }
    }

    fn planned_paths(plan: &InstallPlan<'_>) -> Vec<PathBuf> {
        plan.files
            .iter()
            .map(|planned| planned.relative.clone())
            .collect()
    }

    #[test]
    fn plans_plugin_into_project_plugins_folder() {
        let manifest = manifest_with(&[
            "Engine/Plugins/Marketplace/LineOfSi65fd4e182029V13/LineOfSight.uplugin",
            "Engine/Plugins/Marketplace/LineOfSi65fd4e182029V13/Binaries/Win64/UnrealEditor-LineOfSight.dll",
            "Engine/Plugins/Marketplace/LineOfSi65fd4e182029V13/Content/Sub Dir/M_Sight.uasset",
            "Engine/Plugins/Marketplace/LineOfSi65fd4e182029V13/Source/Nested/Other.uplugin",
            "Engine/Plugins/Marketplace/Other/Ignored.txt",
            "README.txt",
        ]);
        let plan = plan_install(&manifest, InstallKind::Plugin).unwrap();
        let root = PathBuf::from("Plugins").join("LineOfSight");
        assert_eq!(plan.plugin_folder.as_deref(), Some(root.as_path()));
        assert_eq!(
            planned_paths(&plan),
            [
                root.join("LineOfSight.uplugin"),
                root.join("Binaries")
                    .join("Win64")
                    .join("UnrealEditor-LineOfSight.dll"),
                root.join("Content").join("Sub Dir").join("M_Sight.uasset"),
                root.join("Source").join("Nested").join("Other.uplugin"),
            ]
        );
    }

    #[test]
    fn plans_plugin_at_manifest_root() {
        let manifest = manifest_with(&["Bridge.uplugin", "Binaries/Win64/Bridge.dll"]);
        let plan = plan_install(&manifest, InstallKind::Plugin).unwrap();
        let root = PathBuf::from("Plugins").join("Bridge");
        assert_eq!(
            planned_paths(&plan),
            [
                root.join("Bridge.uplugin"),
                root.join("Binaries").join("Win64").join("Bridge.dll")
            ]
        );
    }

    #[test]
    fn rejects_plugins_without_a_usable_descriptor() {
        assert!(plan_install(&manifest_with(&["Content/A.uasset"]), InstallKind::Plugin).is_err());
        assert!(
            plan_install(
                &manifest_with(&["Engine/Plugins/Bad Name/Bad Name.uplugin"]),
                InstallKind::Plugin
            )
            .is_err()
        );
        assert!(plan_install(&manifest_with(&["Pack.png"]), InstallKind::AssetPack).is_err());
        let escaping = manifest_with(&["P/Good.uplugin", "P/../../Escape.dll"]);
        let plan = plan_install(&escaping, InstallKind::Plugin).unwrap();
        assert_eq!(plan.files.len(), 1);
    }

    #[test]
    fn detects_conflicts_per_install_kind() {
        let project = tempfile::tempdir().unwrap();
        let plugin = manifest_with(&["P/Sight.uplugin"]);
        let plugin_plan = plan_install(&plugin, InstallKind::Plugin).unwrap();
        assert_eq!(find_conflict(&plugin_plan, project.path()), None);
        std::fs::create_dir_all(project.path().join("Plugins").join("Sight")).unwrap();
        assert_eq!(
            find_conflict(&plugin_plan, project.path()),
            Some(Conflict::PluginFolder {
                folder: "Plugins/Sight".into()
            })
        );

        let pack = manifest_with(&["Content/Pack/A.uasset", "Content/Pack/B.uasset"]);
        let pack_plan = plan_install(&pack, InstallKind::AssetPack).unwrap();
        assert_eq!(find_conflict(&pack_plan, project.path()), None);
        let existing = project.path().join("Content").join("Pack");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("B.uasset"), b"old").unwrap();
        assert_eq!(
            find_conflict(&pack_plan, project.path()),
            Some(Conflict::Files {
                existing: 1,
                sample: vec!["Content/Pack/B.uasset".into()]
            })
        );
    }
}
