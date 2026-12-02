use crate::platform;
use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LAUNCHER_CLIENT_ID: &str = "34a02cf8f4414e29b15921876da36f9a";
const LAUNCHER_BASIC_CREDENTIALS: &str =
    "MzRhMDJjZjhmNDQxNGUyOWIxNTkyMTg3NmRhMzZmOWE6ZGFhZmJjY2M3Mzc3NDUwMzlkZmZlNTNkOTRmYzc2Y2Y=";
const ACCOUNT_SERVICE: &str = "https://account-public-service-prod03.ol.epicgames.com";
pub(crate) const FAB_HOST: &str = "https://www.fab.com";
const SESSION_FILE: &str = "fab_session.bin";
const LISTING_TYPES_FILE: &str = "fab_listing_types.json";
const MAX_LISTING_LOOKUPS: usize = 60;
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
        Some(match listing_type {
            "3d-model" => ProductType::ThreeD,
            "material" | "decal" | "brush" => ProductType::MaterialsAndTextures,
            "sprites-and-flipbooks" => ProductType::SpritesAndFlipbooks,
            "hdri" => ProductType::Hdri,
            "animation" => ProductType::Animation,
            "audio" => ProductType::Audio,
            "vfx" => ProductType::Vfx,
            "ui" => ProductType::Ui,
            "game-system" => ProductType::GameSystem,
            "game-template" => ProductType::GameTemplate,
            "tool-and-plugin" => ProductType::ToolAndPlugin,
            "tutorials-examples" => ProductType::TutorialsAndExamples,
            _ => return None,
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
    pub listing_id: Option<String>,
    pub category_ids: Vec<String>,
    pub category_name: Option<String>,
    pub product_type: ProductType,
}

impl FabLibraryItem {
    fn is_plugin(&self) -> bool {
        self.distribution_method
            .to_ascii_uppercase()
            .contains("PLUGIN")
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
    custom_attributes: Option<Vec<HashMap<String, serde_json::Value>>>,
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
    id: String,
    #[serde(default)]
    name: Option<String>,
}

fn listing_identifier(attributes: &[HashMap<String, serde_json::Value>]) -> Option<String> {
    attributes
        .iter()
        .find_map(|attribute| attribute.get("ListingIdentifier")?.as_str())
        .map(str::trim)
        .filter(|identifier| !identifier.is_empty())
        .map(str::to_string)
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
            let categories = entry.categories.unwrap_or_default();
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
                listing_id: listing_identifier(&entry.custom_attributes.unwrap_or_default()),
                category_name: categories
                    .iter()
                    .find_map(|category| category.name.clone())
                    .filter(|name| !name.trim().is_empty()),
                category_ids: categories.into_iter().map(|category| category.id).collect(),
                product_type: ProductType::Other,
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

#[derive(Debug, Default)]
pub struct CategoryTaxonomy {
    product_types: HashMap<String, BTreeSet<ProductType>>,
}

#[derive(Deserialize)]
struct CategoryTree {
    results: HashMap<String, Vec<CategoryNode>>,
}

#[derive(Deserialize)]
struct CategoryNode {
    uid: String,
    #[serde(default)]
    children: Vec<CategoryNode>,
}

impl CategoryTaxonomy {
    fn insert_tree(&mut self, product_type: ProductType, nodes: &[CategoryNode]) {
        for node in nodes {
            self.product_types
                .entry(node.uid.clone())
                .or_default()
                .insert(product_type);
            self.insert_tree(product_type, &node.children);
        }
    }

    fn candidates(&self, category_ids: &[String]) -> BTreeSet<ProductType> {
        category_ids
            .iter()
            .filter_map(|category| self.product_types.get(category))
            .flatten()
            .copied()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.product_types.is_empty()
    }
}

fn parse_category_tree(body: &str) -> Result<CategoryTaxonomy> {
    let tree: CategoryTree =
        serde_json::from_str(body).context("Fab category tree is not valid JSON")?;
    let mut taxonomy = CategoryTaxonomy::default();
    for (listing_type, nodes) in &tree.results {
        if let Some(product_type) = ProductType::from_listing_type(listing_type) {
            taxonomy.insert_tree(product_type, nodes);
        }
    }
    Ok(taxonomy)
}

fn fetch_public_json(path: &str) -> Result<String> {
    let url = format!("{FAB_HOST}{path}");
    let mut response = agent()
        .get(&url)
        .header("Accept", "application/json")
        .call()
        .with_context(|| format!("Cannot reach {url}"))?;
    let status = response.status();
    let body = read_body(&mut response)?;
    if !status.is_success() {
        return Err(anyhow!("{url} answered HTTP {status}"));
    }
    Ok(body)
}

fn fetch_category_taxonomy() -> Result<CategoryTaxonomy> {
    parse_category_tree(&fetch_public_json("/i/taxonomy/categories/tree")?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListingDetail {
    listing_type: Option<String>,
}

fn fetch_listing_type(listing_id: &str) -> Result<Option<String>> {
    if !listing_id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err(anyhow!("Unexpected listing identifier {listing_id}"));
    }
    let body = fetch_public_json(&format!("/i/listings/{listing_id}"))?;
    let detail: ListingDetail =
        serde_json::from_str(&body).context("Fab listing detail is not valid JSON")?;
    Ok(detail.listing_type)
}

enum Classification {
    Resolved(ProductType),
    Ambiguous(BTreeSet<ProductType>),
}

fn classify(item: &FabLibraryItem, taxonomy: &CategoryTaxonomy) -> Classification {
    if item.is_plugin() {
        return Classification::Resolved(ProductType::ToolAndPlugin);
    }
    let mut candidates = taxonomy.candidates(&item.category_ids);
    if candidates.contains(&ProductType::GameSystem) {
        candidates.remove(&ProductType::ToolAndPlugin);
    }
    if candidates.contains(&ProductType::ThreeD) {
        candidates.remove(&ProductType::SpritesAndFlipbooks);
    }
    match candidates.first() {
        Some(only) if candidates.len() == 1 => Classification::Resolved(*only),
        _ => Classification::Ambiguous(candidates),
    }
}

fn classify_library(
    items: &mut [FabLibraryItem],
    taxonomy: &CategoryTaxonomy,
    mut lookup: impl FnMut(&str) -> Option<String>,
) {
    for item in items {
        item.product_type = match classify(item, taxonomy) {
            Classification::Resolved(product_type) => product_type,
            Classification::Ambiguous(candidates) => {
                let looked_up = item
                    .listing_id
                    .as_deref()
                    .and_then(&mut lookup)
                    .as_deref()
                    .and_then(ProductType::from_listing_type);
                looked_up
                    .or_else(|| candidates.first().copied())
                    .unwrap_or(ProductType::Other)
            }
        };
    }
}

fn listing_types_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LISTING_TYPES_FILE)
}

fn load_listing_types(data_dir: &Path) -> HashMap<String, String> {
    let path = listing_types_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
            log::warn!("Ignoring unreadable {}: {error}", path.display());
            HashMap::new()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => {
            log::warn!("Cannot read {}: {error}", path.display());
            HashMap::new()
        }
    }
}

fn classify_with_network(data_dir: &Path, items: &mut [FabLibraryItem]) {
    let taxonomy = match fetch_category_taxonomy() {
        Ok(taxonomy) => taxonomy,
        Err(error) => {
            log::warn!("Cannot load the Fab category tree: {error:#}");
            CategoryTaxonomy::default()
        }
    };
    let mut known = load_listing_types(data_dir);
    let mut changed = false;
    let mut remaining_lookups = if taxonomy.is_empty() {
        0
    } else {
        MAX_LISTING_LOOKUPS
    };
    classify_library(items, &taxonomy, |listing_id| {
        if let Some(listing_type) = known.get(listing_id) {
            return Some(listing_type.clone());
        }
        if remaining_lookups == 0 {
            return None;
        }
        remaining_lookups -= 1;
        match fetch_listing_type(listing_id) {
            Ok(Some(listing_type)) => {
                known.insert(listing_id.to_string(), listing_type.clone());
                changed = true;
                Some(listing_type)
            }
            Ok(None) => None,
            Err(error) => {
                log::warn!("Cannot look up Fab listing {listing_id}: {error:#}");
                None
            }
        }
    });
    if changed {
        let path = listing_types_path(data_dir);
        let written = serde_json::to_string_pretty(&known)
            .map_err(anyhow::Error::from)
            .and_then(|text| crate::storage::write_atomically(&path, &text));
        if let Err(error) = written {
            log::warn!("Cannot save {}: {error:#}", path.display());
        }
    }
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
    let mut items = fetch_library(&session)?;
    classify_with_network(data_dir, &mut items);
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

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_RESPONSE: &str = include_str!("../tests/fixtures/fab/token_response.json");
    const TOKEN_ERROR: &str = include_str!("../tests/fixtures/fab/token_error.json");
    const LIBRARY_PAGE: &str = include_str!("../tests/fixtures/fab/library_page.json");
    const LIBRARY_LAST_PAGE: &str = include_str!("../tests/fixtures/fab/library_last_page.json");
    const CATEGORY_TREE: &str = include_str!("../tests/fixtures/fab/category_tree.json");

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
        assert_eq!(
            pack.listing_id.as_deref(),
            Some("00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(pack.category_ids, ["cat-trees"]);
        assert_eq!(pack.category_name.as_deref(), Some("Trees"));
        assert!(pack.is_asset_pack());
        assert_eq!(pack.asset_namespace, "89efe5924d3d467c839449ab6ab52e7f");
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
        assert_eq!(plugin.listing_id, None);
        assert_eq!(plugin.category_name, None);

        let untitled = items.get(2).unwrap();
        assert_eq!(untitled.title, untitled.asset_id);
        assert!(untitled.engine_versions.is_empty());
        assert_eq!(untitled.engine_range_label(), None);
    }

    #[test]
    fn parses_last_library_page() {
        let (items, next) = parse_library_page(LIBRARY_LAST_PAGE).unwrap();
        assert_eq!(next, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items.first().unwrap().product_type, ProductType::Other);
    }

    fn item_in(category: &str, method: &str, listing_id: Option<&str>) -> FabLibraryItem {
        FabLibraryItem {
            asset_id: category.into(),
            asset_namespace: String::new(),
            title: category.into(),
            distribution_method: method.into(),
            url: String::new(),
            engine_versions: Vec::new(),
            project_versions: Vec::new(),
            listing_id: listing_id.map(str::to_string),
            category_ids: vec![category.into()],
            category_name: None,
            product_type: ProductType::Other,
        }
    }

    #[test]
    fn parses_category_tree_by_listing_type() {
        let taxonomy = parse_category_tree(CATEGORY_TREE).unwrap();
        let candidates = |category: &str| taxonomy.candidates(&[category.to_string()]);
        assert_eq!(
            candidates("cat-trees"),
            BTreeSet::from([ProductType::ThreeD, ProductType::SpritesAndFlipbooks])
        );
        assert_eq!(
            candidates("cat-nature-plants"),
            BTreeSet::from([ProductType::ThreeD, ProductType::SpritesAndFlipbooks])
        );
        assert_eq!(
            candidates("cat-variety"),
            BTreeSet::from([
                ProductType::MaterialsAndTextures,
                ProductType::Animation,
                ProductType::Vfx
            ])
        );
        assert!(candidates("cat-bundle-only").is_empty());
        assert!(candidates("unknown").is_empty());
    }

    #[test]
    fn classifies_library_items() {
        let taxonomy = parse_category_tree(CATEGORY_TREE).unwrap();
        let mut items = vec![
            item_in("cat-trees", "ASSET_PACK", None),
            item_in("cat-engine-tools", "ASSET_PACK", None),
            item_in("cat-engine-tools", "CODE_PLUGIN", None),
            item_in("unknown", "CODE_PLUGIN", None),
            item_in("cat-ambient", "ASSET_PACK", None),
            item_in("cat-rpg", "COMPLETE_PROJECT", None),
            item_in("cat-variety", "ASSET_PACK", Some("listing-vfx")),
            item_in("cat-variety", "ASSET_PACK", Some("listing-unknown")),
            item_in("cat-variety", "ASSET_PACK", None),
            item_in("unknown", "ASSET_PACK", Some("listing-hdri")),
            item_in("unknown", "ASSET_PACK", None),
        ];
        let mut looked_up = Vec::new();
        classify_library(&mut items, &taxonomy, |listing_id| {
            looked_up.push(listing_id.to_string());
            match listing_id {
                "listing-vfx" => Some("vfx".into()),
                "listing-hdri" => Some("hdri".into()),
                _ => None,
            }
        });
        let types: Vec<ProductType> = items.iter().map(|item| item.product_type).collect();
        assert_eq!(
            types,
            [
                ProductType::ThreeD,
                ProductType::GameSystem,
                ProductType::ToolAndPlugin,
                ProductType::ToolAndPlugin,
                ProductType::Audio,
                ProductType::GameTemplate,
                ProductType::Vfx,
                ProductType::MaterialsAndTextures,
                ProductType::MaterialsAndTextures,
                ProductType::Hdri,
                ProductType::Other,
            ]
        );
        assert_eq!(
            looked_up,
            ["listing-vfx", "listing-unknown", "listing-hdri"]
        );
    }

    #[test]
    fn maps_listing_types_to_product_types() {
        assert_eq!(
            ProductType::from_listing_type("decal"),
            Some(ProductType::MaterialsAndTextures)
        );
        assert_eq!(
            ProductType::from_listing_type("tutorials-examples"),
            Some(ProductType::TutorialsAndExamples)
        );
        assert_eq!(ProductType::from_listing_type("bundle"), None);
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
