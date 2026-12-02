use crate::platform;
use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LAUNCHER_CLIENT_ID: &str = "34a02cf8f4414e29b15921876da36f9a";
const LAUNCHER_BASIC_CREDENTIALS: &str =
    "MzRhMDJjZjhmNDQxNGUyOWIxNTkyMTg3NmRhMzZmOWE6ZGFhZmJjY2M3Mzc3NDUwMzlkZmZlNTNkOTRmYzc2Y2Y=";
const ACCOUNT_SERVICE: &str = "https://account-public-service-prod03.ol.epicgames.com";
pub(crate) const FAB_HOST: &str = "https://www.fab.com";
const SESSION_FILE: &str = "fab_session.bin";
const LIBRARY_PAGE_SIZE: &str = "100";
const MAX_LIBRARY_PAGES: usize = 500;
const REFRESH_MARGIN_SECONDS: i64 = 5 * 60;
const USER_AGENT: &str = concat!("UnrealHub/", env!("CARGO_PKG_VERSION"));

#[derive(Debug)]
pub struct SessionExpired;

impl std::fmt::Display for SessionExpired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(tr!(
            "Epic 로그인이 만료되었습니다. 다시 로그인하세요.",
            "Your Epic sign-in has expired. Sign in again."
        ))
    }
}

impl std::error::Error for SessionExpired {}

pub fn is_session_expired(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SessionExpired>().is_some()
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabSession {
    pub account_id: String,
    pub display_name: String,
    access_token: String,
    access_expires_at: i64,
    refresh_token: String,
    refresh_expires_at: i64,
}

impl FabSession {
    fn needs_refresh(&self, now: i64) -> bool {
        self.access_expires_at - REFRESH_MARGIN_SECONDS <= now
    }

    fn refresh_expired(&self, now: i64) -> bool {
        self.refresh_expires_at <= now
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProductType {
    ThreeD,
    MaterialsAndTextures,
    SpritesAndFlipbooks,
    Hdri,
    Animation,
    Audio,
    Vfx,
    Ui,
    GameSystem,
    GameTemplate,
    ToolAndPlugin,
    TutorialsAndExamples,
    Other,
}

impl ProductType {
    pub const ALL: [ProductType; 13] = [
        ProductType::ThreeD,
        ProductType::MaterialsAndTextures,
        ProductType::SpritesAndFlipbooks,
        ProductType::Hdri,
        ProductType::Animation,
        ProductType::Audio,
        ProductType::Vfx,
        ProductType::Ui,
        ProductType::GameSystem,
        ProductType::GameTemplate,
        ProductType::ToolAndPlugin,
        ProductType::TutorialsAndExamples,
        ProductType::Other,
    ];

    pub fn from_listing_type(listing_type: &str) -> Option<ProductType> {
        let key: String = listing_type
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|character| character.to_ascii_lowercase())
            .collect();
        let singular = key.strip_suffix('s').unwrap_or(&key);
        Some(match singular {
            "3d" | "3dmodel" => ProductType::ThreeD,
            "materialtexture" | "materialstexture" | "materialandtexture" | "material"
            | "decal" | "brushe" | "brush" => ProductType::MaterialsAndTextures,
            "spritesandflipbook" | "spritesflipbook" | "spriteandflipbook" => {
                ProductType::SpritesAndFlipbooks
            }
            "hdri" => ProductType::Hdri,
            "animation" => ProductType::Animation,
            "audio" => ProductType::Audio,
            "vfx" => ProductType::Vfx,
            "ui" => ProductType::Ui,
            "gamesystem" => ProductType::GameSystem,
            "gametemplate" => ProductType::GameTemplate,
            "toolsplugin" | "toolsandplugin" | "toolandplugin" => ProductType::ToolAndPlugin,
            "tutorialsexample" | "tutorialsandexample" => ProductType::TutorialsAndExamples,
            _ => return None,
        })
    }

    fn classify(listing_type: Option<&str>, distribution_method: &str) -> ProductType {
        listing_type
            .and_then(ProductType::from_listing_type)
            .unwrap_or_else(|| {
                if is_plugin_method(distribution_method) {
                    ProductType::ToolAndPlugin
                } else {
                    ProductType::Other
                }
            })
    }

    pub fn label(self) -> &'static str {
        match self {
            ProductType::ThreeD => "3D",
            ProductType::MaterialsAndTextures => tr!("머티리얼 및 텍스처", "Materials & Textures"),
            ProductType::SpritesAndFlipbooks => tr!("스프라이트 및 플립북", "Sprites & Flipbooks"),
            ProductType::Hdri => "HDRI",
            ProductType::Animation => tr!("애니메이션", "Animations"),
            ProductType::Audio => tr!("오디오", "Audio"),
            ProductType::Vfx => "VFX",
            ProductType::Ui => "UI",
            ProductType::GameSystem => tr!("게임 시스템", "Game Systems"),
            ProductType::GameTemplate => tr!("게임 템플릿", "Game Templates"),
            ProductType::ToolAndPlugin => tr!("툴 및 플러그인", "Tools & Plugins"),
            ProductType::TutorialsAndExamples => tr!("튜토리얼 & 예시", "Tutorials & Examples"),
            ProductType::Other => tr!("기타", "Other"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FabProjectVersion {
    pub artifact_id: String,
    pub engine_versions: Vec<String>,
}

impl FabProjectVersion {
    pub fn engine_range_label(&self) -> Option<String> {
        engine_range_label(&self.engine_versions)
    }

    pub fn supports(&self, major: u32, minor: u32) -> bool {
        self.engine_versions
            .iter()
            .any(|version| version_key(version).get(..2) == Some(&[major, minor][..]))
    }
}

fn engine_range_label(versions: &[String]) -> Option<String> {
    match versions {
        [] => None,
        [single] => Some(single.clone()),
        [first, .., last] if versions.len() > 3 => Some(format!("{first} – {last}")),
        versions => Some(versions.join(", ")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FabLibraryItem {
    pub asset_id: String,
    pub asset_namespace: String,
    pub title: String,
    pub distribution_method: String,
    pub url: String,
    pub engine_versions: Vec<String>,
    pub project_versions: Vec<FabProjectVersion>,
    pub category_name: Option<String>,
    pub product_type: ProductType,
    pub thumbnail_url: Option<String>,
}

fn is_plugin_method(distribution_method: &str) -> bool {
    distribution_method.to_ascii_uppercase().contains("PLUGIN")
}

impl FabLibraryItem {
    pub fn is_plugin(&self) -> bool {
        is_plugin_method(&self.distribution_method)
    }

    pub fn is_asset_pack(&self) -> bool {
        self.distribution_method.eq_ignore_ascii_case("ASSET_PACK")
    }

    pub fn engine_range_label(&self) -> Option<String> {
        engine_range_label(&self.engine_versions)
    }
}

pub fn authorization_url() -> String {
    format!(
        "https://www.epicgames.com/id/login?redirectUrl=https%3A%2F%2Fwww.epicgames.com%2Fid%2Fapi%2Fredirect%3FclientId%3D{LAUNCHER_CLIENT_ID}%26responseType%3Dcode"
    )
}

pub fn extract_authorization_code(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|_| {
            tr_anyhow!(
                "붙여넣은 내용을 해석할 수 없습니다. 페이지 전체를 그대로 복사하세요.",
                "Cannot read the pasted text. Copy the whole page as it is."
            )
        })?;
        return match value
            .get("authorizationCode")
            .and_then(|code| code.as_str())
        {
            Some(code) if is_authorization_code(code) => Ok(code.to_string()),
            _ => Err(tr_anyhow!(
                "인증 코드가 비어 있습니다. 브라우저에서 Epic에 로그인한 뒤 페이지를 다시 여세요.",
                "The authorization code is empty. Sign in to Epic in the browser, then reopen the page."
            )),
        };
    }
    let unquoted = trimmed.trim_matches('"');
    if is_authorization_code(unquoted) {
        return Ok(unquoted.to_string());
    }
    Err(tr_anyhow!(
        "인증 코드를 찾을 수 없습니다. 로그인 페이지에 표시된 내용 전체를 붙여넣으세요.",
        "No authorization code found. Paste everything the sign-in page shows."
    ))
}

fn is_authorization_code(text: &str) -> bool {
    text.len() == 32
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct EpicErrorBody {
    #[serde(rename = "errorCode")]
    error_code: Option<String>,
    #[serde(rename = "errorMessage")]
    error_message: Option<String>,
    error: Option<String>,
}

struct EpicError {
    message: String,
    grant_rejected: bool,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    refresh_expires: Option<i64>,
    account_id: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

fn parse_token_response(body: &str, now: i64) -> Result<FabSession> {
    let response: TokenResponse =
        serde_json::from_str(body).context("Epic token response is not valid JSON")?;
    let missing = |field: &str| anyhow!("Epic token response has no {field}");
    let access_token = response
        .access_token
        .ok_or_else(|| missing("access_token"))?;
    let refresh_token = response
        .refresh_token
        .ok_or_else(|| missing("refresh_token"))?;
    let account_id = response.account_id.ok_or_else(|| missing("account_id"))?;
    Ok(FabSession {
        display_name: response.display_name.unwrap_or_else(|| account_id.clone()),
        account_id,
        access_token,
        access_expires_at: now.saturating_add(response.expires_in.unwrap_or(0)),
        refresh_token,
        refresh_expires_at: now.saturating_add(response.refresh_expires.unwrap_or(0)),
    })
}

fn describe_epic_error(body: &str) -> Option<EpicError> {
    let parsed: EpicErrorBody = serde_json::from_str(body).ok()?;
    let code = parsed.error_code.unwrap_or_default();
    let grant_rejected = parsed.error.as_deref() == Some("invalid_grant")
        || code.ends_with("authorization_code_not_found")
        || code.ends_with("invalid_refresh_token");
    Some(EpicError {
        message: parsed.error_message.unwrap_or(code),
        grant_rejected,
    })
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent(USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into()
}

pub(crate) fn read_body(response: &mut ureq::http::Response<ureq::Body>) -> Result<String> {
    response
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()
        .context(tr!(
            "Epic 서버 응답을 읽지 못했습니다",
            "Failed to read the Epic server response"
        ))
}

fn request_token(form: &[(&str, &str)]) -> Result<FabSession> {
    let mut response = agent()
        .post(format!("{ACCOUNT_SERVICE}/account/api/oauth/token"))
        .header(
            "Authorization",
            format!("basic {LAUNCHER_BASIC_CREDENTIALS}"),
        )
        .send_form(form.iter().copied())
        .context(tr!(
            "Epic 계정 서버에 연결하지 못했습니다",
            "Cannot reach the Epic account server"
        ))?;
    let status = response.status();
    let body = read_body(&mut response)?;
    if status.is_success() {
        return parse_token_response(&body, unix_now());
    }
    match describe_epic_error(&body) {
        Some(error) if error.grant_rejected => Err(SessionExpired.into()),
        Some(EpicError { message, .. }) => Err(tr_anyhow!(
            "Epic 로그인 실패: {message}",
            "Epic sign-in failed: {message}"
        )),
        None => Err(tr_anyhow!(
            "Epic 로그인 실패 (HTTP {})",
            "Epic sign-in failed (HTTP {})",
            status.as_u16()
        )),
    }
}

pub fn sign_in_with_authorization_code(code: &str) -> Result<FabSession> {
    request_token(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("token_type", "eg1"),
    ])
    .map_err(|error| {
        if is_session_expired(&error) {
            tr_anyhow!(
                "인증 코드가 만료되었거나 이미 사용되었습니다. 로그인 페이지를 다시 열어 새 코드를 받으세요.",
                "The authorization code expired or was already used. Reopen the sign-in page for a new code."
            )
        } else {
            error
        }
    })
}

pub fn ensure_fresh(session: &FabSession) -> Result<Option<FabSession>> {
    let now = unix_now();
    if !session.needs_refresh(now) {
        return Ok(None);
    }
    if session.refresh_expired(now) {
        return Err(SessionExpired.into());
    }
    request_token(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &session.refresh_token),
        ("token_type", "eg1"),
    ])
    .map(Some)
}

pub fn sign_out(session: &FabSession) -> Result<()> {
    let mut response = agent()
        .delete(format!(
            "{ACCOUNT_SERVICE}/account/api/oauth/sessions/kill/{}",
            session.access_token
        ))
        .header("Authorization", format!("bearer {}", session.access_token))
        .call()
        .context("Cannot reach the Epic account server")?;
    let status = response.status();
    if status.is_success() || status.as_u16() == 401 {
        return Ok(());
    }
    let body = read_body(&mut response).unwrap_or_default();
    Err(anyhow!(
        "Epic session kill failed with HTTP {status}: {body}"
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryPage {
    #[serde(default)]
    results: Vec<LibraryEntry>,
    #[serde(default)]
    cursors: Option<LibraryCursors>,
}

#[derive(Deserialize)]
struct LibraryCursors {
    next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryEntry {
    asset_id: String,
    #[serde(default)]
    asset_namespace: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    distribution_method: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    project_versions: Option<Vec<ProjectVersion>>,
    #[serde(default)]
    categories: Option<Vec<LibraryCategory>>,
    #[serde(default)]
    listing_type: Option<String>,
    #[serde(default)]
    images: Option<Vec<LibraryImage>>,
}

#[derive(Deserialize)]
struct LibraryImage {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectVersion {
    #[serde(default)]
    artifact_id: Option<String>,
    #[serde(default)]
    engine_versions: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct LibraryCategory {
    #[serde(default)]
    name: Option<String>,
}

fn version_key(version: &str) -> Vec<u32> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

fn normalize_engine_versions(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut versions: Vec<String> = raw
        .into_iter()
        .map(|version| {
            version
                .trim()
                .trim_start_matches("UE_")
                .trim_start_matches("ue_")
                .to_string()
        })
        .filter(|version| !version.is_empty())
        .collect();
    versions.sort_by_key(|version| version_key(version));
    versions.dedup();
    versions
}

fn parse_library_page(body: &str) -> Result<(Vec<FabLibraryItem>, Option<String>)> {
    let page: LibraryPage =
        serde_json::from_str(body).context("Fab library response is not valid JSON")?;
    let items = page
        .results
        .into_iter()
        .map(|entry| {
            let raw_versions = entry.project_versions.unwrap_or_default();
            let engine_versions = normalize_engine_versions(
                raw_versions
                    .iter()
                    .flat_map(|version| version.engine_versions.clone().unwrap_or_default()),
            );
            let mut project_versions: Vec<FabProjectVersion> = raw_versions
                .into_iter()
                .filter_map(|version| {
                    let artifact_id = version.artifact_id?.trim().to_string();
                    (!artifact_id.is_empty()).then(|| FabProjectVersion {
                        artifact_id,
                        engine_versions: normalize_engine_versions(
                            version.engine_versions.unwrap_or_default(),
                        ),
                    })
                })
                .collect();
            project_versions.sort_by_key(|version| {
                version
                    .engine_versions
                    .last()
                    .map(|latest| version_key(latest))
                    .unwrap_or_default()
            });
            let product_type = ProductType::classify(
                entry.listing_type.as_deref(),
                entry.distribution_method.as_deref().unwrap_or_default(),
            );
            FabLibraryItem {
                title: entry
                    .title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| entry.asset_id.clone()),
                asset_id: entry.asset_id,
                asset_namespace: entry.asset_namespace.unwrap_or_default(),
                project_versions,
                distribution_method: entry.distribution_method.unwrap_or_default(),
                url: entry.url.unwrap_or_default(),
                engine_versions,
                category_name: entry
                    .categories
                    .unwrap_or_default()
                    .into_iter()
                    .find_map(|category| category.name)
                    .filter(|name| !name.trim().is_empty()),
                product_type,
                thumbnail_url: entry
                    .images
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|image| image.url)
                    .find(|url| is_allowed_thumbnail_url(url)),
            }
        })
        .collect();
    let next = page
        .cursors
        .and_then(|cursors| cursors.next)
        .filter(|cursor| !cursor.is_empty());
    Ok((items, next))
}

fn fetch_library_page(
    session: &FabSession,
    cursor: Option<&str>,
) -> Result<(Vec<FabLibraryItem>, Option<String>)> {
    let mut request = agent()
        .get(format!(
            "{FAB_HOST}/e/accounts/{}/ue/library",
            session.account_id
        ))
        .query("count", LIBRARY_PAGE_SIZE)
        .header("Authorization", format!("Bearer {}", session.access_token));
    if let Some(cursor) = cursor {
        request = request.query("cursor", cursor);
    }
    let mut response = request.call().context(tr!(
        "Fab 서버에 연결하지 못했습니다",
        "Cannot reach the Fab server"
    ))?;
    let status = response.status();
    let body = read_body(&mut response)?;
    if status.as_u16() == 401 {
        return Err(SessionExpired.into());
    }
    if !status.is_success() {
        log::warn!("Fab library request failed with HTTP {status}: {body}");
        return Err(tr_anyhow!(
            "Fab 라이브러리를 불러오지 못했습니다 (HTTP {})",
            "Failed to load the Fab library (HTTP {})",
            status.as_u16()
        ));
    }
    parse_library_page(&body)
}

pub fn fetch_library(session: &FabSession) -> Result<Vec<FabLibraryItem>> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_LIBRARY_PAGES {
        let (page, next) = fetch_library_page(session, cursor.as_deref())?;
        items.extend(page);
        match next {
            Some(next) if cursor.as_deref() != Some(next.as_str()) => cursor = Some(next),
            _ => break,
        }
    }
    items.sort_by_key(|item| item.title.to_lowercase());
    Ok(items)
}

pub struct SignedInLibrary {
    pub session: FabSession,
    pub items: Vec<FabLibraryItem>,
}

fn forget_expired_session<T>(data_dir: &Path, result: Result<T>) -> Result<T> {
    if let Err(error) = &result
        && is_session_expired(error)
        && let Err(delete_error) = delete_session(data_dir)
    {
        log::warn!("Cannot delete the expired Fab session: {delete_error:#}");
    }
    result
}

pub fn fresh_session(data_dir: &Path, fallback: FabSession) -> Result<FabSession> {
    let session = match load_session(data_dir) {
        Ok(Some(stored)) if stored.account_id == fallback.account_id => stored,
        Ok(_) => fallback,
        Err(error) => {
            log::warn!("Cannot read the stored Fab session: {error:#}");
            fallback
        }
    };
    let result = match ensure_fresh(&session) {
        Ok(Some(refreshed)) => save_session(data_dir, &refreshed).map(|()| refreshed),
        Ok(None) => Ok(session),
        Err(error) => Err(error),
    };
    forget_expired_session(data_dir, result)
}

pub(crate) fn bearer(session: &FabSession) -> String {
    format!("Bearer {}", session.access_token)
}

fn refresh_and_fetch(data_dir: &Path, session: FabSession) -> Result<SignedInLibrary> {
    let session = fresh_session(data_dir, session)?;
    let items = fetch_library(&session)?;
    Ok(SignedInLibrary { session, items })
}

pub fn load_library(data_dir: &Path, session: FabSession) -> Result<SignedInLibrary> {
    forget_expired_session(data_dir, refresh_and_fetch(data_dir, session))
}

pub fn restore_library(data_dir: &Path) -> Result<Option<SignedInLibrary>> {
    let session = match load_session(data_dir) {
        Ok(Some(session)) => session,
        Ok(None) => return Ok(None),
        Err(error) => {
            log::warn!("Discarding an unreadable Fab session: {error:#}");
            delete_session(data_dir)?;
            return Ok(None);
        }
    };
    load_library(data_dir, session).map(Some)
}

pub fn sign_in(data_dir: &Path, authorization_code: &str) -> Result<SignedInLibrary> {
    let session = sign_in_with_authorization_code(authorization_code)?;
    save_session(data_dir, &session)?;
    load_library(data_dir, session)
}

pub fn sign_out_and_forget(data_dir: &Path, session: &FabSession) -> Result<()> {
    if let Err(error) = sign_out(session) {
        log::warn!("Cannot end the Epic session: {error:#}");
    }
    delete_session(data_dir)
}

fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SESSION_FILE)
}

pub fn load_session(data_dir: &Path) -> Result<Option<FabSession>> {
    let path = session_path(data_dir);
    let protected = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot read {}", path.display()));
        }
    };
    let plain = platform::unprotect_user_data(&protected)
        .with_context(|| format!("Cannot decrypt {}", path.display()))?;
    let session = serde_json::from_slice(&plain)
        .with_context(|| format!("Cannot parse {}", path.display()))?;
    Ok(Some(session))
}

pub fn save_session(data_dir: &Path, session: &FabSession) -> Result<()> {
    let path = session_path(data_dir);
    let plain = serde_json::to_vec(session)?;
    let protected = platform::protect_user_data(&plain).context("Cannot encrypt the session")?;
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("Cannot create {}", data_dir.display()))?;
    let mut temporary_name = path.as_os_str().to_owned();
    temporary_name.push(".tmp");
    let temporary = PathBuf::from(temporary_name);
    std::fs::write(&temporary, protected)
        .with_context(|| format!("Cannot write {}", temporary.display()))?;
    std::fs::rename(&temporary, &path).with_context(|| format!("Cannot replace {}", path.display()))
}

pub fn delete_session(data_dir: &Path) -> Result<()> {
    let path = session_path(data_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Cannot delete {}", path.display())),
    }
}

const THUMBNAIL_DIRECTORY: &str = "fab_thumbnails";
const THUMBNAIL_WIDTH: u32 = 192;
const THUMBNAIL_HEIGHT: u32 = 108;
const THUMBNAIL_DOWNLOAD_LIMIT: u64 = 32 * 1024 * 1024;
const THUMBNAIL_HOSTS: [&str; 2] = ["media.fab.com", "cdn1.epicgames.com"];

fn is_allowed_thumbnail_url(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .is_some_and(|host| THUMBNAIL_HOSTS.contains(&host.to_ascii_lowercase().as_str()))
}

fn thumbnail_cache_path(data_dir: &Path, url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    data_dir
        .join(THUMBNAIL_DIRECTORY)
        .join(format!("{name}.png"))
}

pub fn cached_thumbnail(data_dir: &Path, url: &str) -> Result<PathBuf> {
    if !is_allowed_thumbnail_url(url) {
        return Err(anyhow!("Thumbnail host is not allowed: {url}"));
    }
    let path = thumbnail_cache_path(data_dir, url);
    if path.is_file() {
        return Ok(path);
    }
    let mut response = agent()
        .get(url)
        .call()
        .with_context(|| format!("Cannot download thumbnail {url}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "Thumbnail download failed with HTTP {status}: {url}"
        ));
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(THUMBNAIL_DOWNLOAD_LIMIT)
        .read_to_vec()
        .with_context(|| format!("Cannot read thumbnail {url}"))?;
    write_thumbnail(&bytes, &path).with_context(|| format!("Cannot cache thumbnail {url}"))?;
    Ok(path)
}

fn write_thumbnail(bytes: &[u8], path: &Path) -> Result<()> {
    let thumbnail = image::load_from_memory(bytes)
        .context("Cannot decode the image")?
        .resize_to_fill(
            THUMBNAIL_WIDTH,
            THUMBNAIL_HEIGHT,
            image::imageops::FilterType::Triangle,
        );
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)
            .with_context(|| format!("Cannot create {}", directory.display()))?;
    }
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    thumbnail
        .save_with_format(&temporary, image::ImageFormat::Png)
        .with_context(|| format!("Cannot write {}", temporary.display()))?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        if let Err(cleanup) = std::fs::remove_file(&temporary) {
            log::warn!("Cannot remove {}: {cleanup}", temporary.display());
        }
        if !path.is_file() {
            return Err(error).with_context(|| format!("Cannot write {}", path.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_RESPONSE: &str = include_str!("../tests/fixtures/fab/token_response.json");
    const TOKEN_ERROR: &str = include_str!("../tests/fixtures/fab/token_error.json");
    const LIBRARY_PAGE: &str = include_str!("../tests/fixtures/fab/library_page.json");
    const LIBRARY_LAST_PAGE: &str = include_str!("../tests/fixtures/fab/library_last_page.json");

    fn sample_session(access_expires_at: i64, refresh_expires_at: i64) -> FabSession {
        FabSession {
            account_id: "account".into(),
            display_name: "Tester".into(),
            access_token: "access".into(),
            access_expires_at,
            refresh_token: "refresh".into(),
            refresh_expires_at,
        }
    }

    #[test]
    fn extracts_code_from_redirect_page_json() {
        let page = r#"{"warning":"Do not share this code","redirectUrl":"https://localhost/launcher/authorized?code=0123456789abcdef0123456789ABCDEF","authorizationCode":"0123456789abcdef0123456789ABCDEF","exchangeCode":null,"sid":null}"#;
        assert_eq!(
            extract_authorization_code(page).unwrap(),
            "0123456789abcdef0123456789ABCDEF"
        );
    }

    #[test]
    fn extracts_bare_or_quoted_code() {
        let code = "0123456789abcdef0123456789abcdef";
        assert_eq!(extract_authorization_code(code).unwrap(), code);
        assert_eq!(
            extract_authorization_code(&format!("  \"{code}\"\n")).unwrap(),
            code
        );
    }

    #[test]
    fn rejects_missing_or_malformed_codes() {
        assert!(extract_authorization_code(r#"{"authorizationCode":null}"#).is_err());
        assert!(extract_authorization_code("{ not json").is_err());
        assert!(extract_authorization_code("short").is_err());
        assert!(extract_authorization_code("0123456789abcdef0123456789abcde!").is_err());
    }

    #[test]
    fn parses_token_response() {
        let session = parse_token_response(TOKEN_RESPONSE, 1_000).unwrap();
        assert_eq!(session.account_id, "4f1c7d2e9a8b4c3d9e0f1a2b3c4d5e6f");
        assert_eq!(session.display_name, "FixtureUser");
        assert_eq!(session.access_token, "fixture-access-token");
        assert_eq!(session.refresh_token, "fixture-refresh-token");
        assert_eq!(session.access_expires_at, 1_000 + 7200);
        assert_eq!(session.refresh_expires_at, 1_000 + 28800);
    }

    #[test]
    fn token_error_is_not_a_session() {
        assert!(parse_token_response(TOKEN_ERROR, 0).is_err());
        let error = describe_epic_error(TOKEN_ERROR).unwrap();
        assert!(error.grant_rejected);
        assert!(error.message.starts_with("Sorry the authorization code"));
        let other = describe_epic_error(
            r#"{"errorCode":"errors.com.epicgames.common.throttled","errorMessage":"Slow down","error":"too_many"}"#,
        )
        .unwrap();
        assert!(!other.grant_rejected);
        assert_eq!(other.message, "Slow down");
    }

    #[test]
    fn decides_when_to_refresh() {
        let session = sample_session(10_000, 50_000);
        assert!(!session.needs_refresh(10_000 - REFRESH_MARGIN_SECONDS - 1));
        assert!(session.needs_refresh(10_000 - REFRESH_MARGIN_SECONDS));
        assert!(!session.refresh_expired(49_999));
        assert!(session.refresh_expired(50_000));
    }

    #[test]
    fn parses_library_page_with_cursor() {
        let (items, next) = parse_library_page(LIBRARY_PAGE).unwrap();
        assert_eq!(next.as_deref(), Some("cD0yMDI1LTAxLTAx"));
        assert_eq!(items.len(), 3);

        let pack = items.first().unwrap();
        assert_eq!(pack.asset_id, "a1b2c3d4e5f60718293a4b5c6d7e8f90");
        assert_eq!(pack.title, "Stylized Forest Pack");
        assert_eq!(pack.engine_versions, ["4.27", "5.0", "5.1", "5.3", "5.4"]);
        assert_eq!(pack.engine_range_label().as_deref(), Some("4.27 – 5.4"));
        assert_eq!(pack.product_type, ProductType::ThreeD);
        assert_eq!(pack.category_name.as_deref(), Some("Trees"));
        assert!(pack.is_asset_pack());
        assert_eq!(pack.asset_namespace, "89efe5924d3d467c839449ab6ab52e7f");
        assert_eq!(
            pack.thumbnail_url.as_deref(),
            Some("https://media.fab.com/image_previews/gallery_images/forest/featured.jpg")
        );
        let artifacts: Vec<&str> = pack
            .project_versions
            .iter()
            .map(|version| version.artifact_id.as_str())
            .collect();
        assert_eq!(artifacts, ["StylizedForestF4", "StylizedForestF5"]);
        let latest = pack.project_versions.last().unwrap();
        assert_eq!(latest.engine_versions, ["5.0", "5.1", "5.3", "5.4"]);
        assert!(latest.supports(5, 3));
        assert!(!latest.supports(5, 2));
        assert!(!latest.supports(4, 27));
        assert!(pack.project_versions[0].supports(4, 27));

        let plugin = items.get(1).unwrap();
        assert!(plugin.is_plugin());
        assert!(!plugin.is_asset_pack());
        assert_eq!(plugin.engine_range_label().as_deref(), Some("5.5, 5.6"));
        assert_eq!(plugin.product_type, ProductType::ToolAndPlugin);
        assert_eq!(plugin.category_name, None);
        assert_eq!(plugin.thumbnail_url, None);

        let untitled = items.get(2).unwrap();
        assert_eq!(untitled.title, untitled.asset_id);
        assert_eq!(untitled.product_type, ProductType::GameTemplate);
        assert!(untitled.engine_versions.is_empty());
        assert_eq!(untitled.engine_range_label(), None);
    }

    #[test]
    fn allows_thumbnails_only_from_known_https_hosts() {
        assert!(is_allowed_thumbnail_url(
            "https://media.fab.com/image_previews/a.jpg"
        ));
        assert!(is_allowed_thumbnail_url(
            "https://CDN1.epicgames.com/item/ue/logo-845a"
        ));
        assert!(!is_allowed_thumbnail_url("http://media.fab.com/a.jpg"));
        assert!(!is_allowed_thumbnail_url(
            "https://media.fab.com.evil.test/a.jpg"
        ));
        assert!(!is_allowed_thumbnail_url(
            "https://evil.test/media.fab.com/a.jpg"
        ));
        assert!(!is_allowed_thumbnail_url("file:///C:/a.jpg"));
    }

    #[test]
    fn caches_thumbnails_by_url_as_resized_png() {
        let data_dir = std::env::temp_dir().join(format!(
            "unreal-hub-thumbnail-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let first = thumbnail_cache_path(&data_dir, "https://media.fab.com/a.jpg");
        let second = thumbnail_cache_path(&data_dir, "https://media.fab.com/b.jpg");
        assert_ne!(first, second);
        assert_eq!(
            first,
            thumbnail_cache_path(&data_dir, "https://media.fab.com/a.jpg")
        );
        assert!(first.starts_with(data_dir.join(THUMBNAIL_DIRECTORY)));

        let source = image::RgbImage::from_pixel(640, 200, image::Rgb([10, 120, 200]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        source
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        write_thumbnail(encoded.get_ref(), &first).unwrap();
        let cached = image::open(&first).unwrap();
        assert_eq!(cached.width(), THUMBNAIL_WIDTH);
        assert_eq!(cached.height(), THUMBNAIL_HEIGHT);

        assert!(write_thumbnail(b"not an image", &second).is_err());
        assert!(!second.exists());
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn parses_last_library_page() {
        let (items, next) = parse_library_page(LIBRARY_LAST_PAGE).unwrap();
        assert_eq!(next, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items.first().unwrap().product_type, ProductType::Other);
    }

    #[test]
    fn maps_listing_types_to_product_types() {
        let cases = [
            ("3D", ProductType::ThreeD),
            ("Material & Textures", ProductType::MaterialsAndTextures),
            ("Materials & Textures", ProductType::MaterialsAndTextures),
            ("Sprites & Flipbooks", ProductType::SpritesAndFlipbooks),
            ("HDRIs", ProductType::Hdri),
            ("Animations", ProductType::Animation),
            ("Audio", ProductType::Audio),
            ("VFX", ProductType::Vfx),
            ("UI", ProductType::Ui),
            ("Game Systems", ProductType::GameSystem),
            ("Game Templates", ProductType::GameTemplate),
            ("Tools & Plugins", ProductType::ToolAndPlugin),
            ("Tutorials & Examples", ProductType::TutorialsAndExamples),
            ("3d-model", ProductType::ThreeD),
            ("decal", ProductType::MaterialsAndTextures),
            ("tool-and-plugin", ProductType::ToolAndPlugin),
        ];
        for (listing_type, expected) in cases {
            assert_eq!(
                ProductType::from_listing_type(listing_type),
                Some(expected),
                "{listing_type}"
            );
        }
        assert_eq!(ProductType::from_listing_type("Legacy"), None);
        assert_eq!(ProductType::from_listing_type(""), None);
    }

    #[test]
    fn falls_back_on_distribution_method() {
        assert_eq!(
            ProductType::classify(Some("Legacy"), "CODE_PLUGIN"),
            ProductType::ToolAndPlugin
        );
        assert_eq!(
            ProductType::classify(None, "ASSET_PACK"),
            ProductType::Other
        );
        assert_eq!(
            ProductType::classify(Some("VFX"), "COMPLETE_PROJECT"),
            ProductType::Vfx
        );
    }

    #[test]
    fn session_round_trips_through_storage() {
        let directory = tempfile::tempdir().unwrap();
        assert!(load_session(directory.path()).unwrap().is_none());
        let session = sample_session(1, 2);
        save_session(directory.path(), &session).unwrap();
        if cfg!(windows) {
            let stored = std::fs::read(directory.path().join(SESSION_FILE)).unwrap();
            assert!(!String::from_utf8_lossy(&stored).contains("refresh"));
        }
        assert!(load_session(directory.path()).unwrap() == Some(session));
        delete_session(directory.path()).unwrap();
        assert!(load_session(directory.path()).unwrap().is_none());
        delete_session(directory.path()).unwrap();
    }
}
