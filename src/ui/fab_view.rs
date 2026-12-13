use crate::fab::{self, FabLibraryItem, FabSession, SignedInLibrary};
use crate::fab_bridge::{
    self, BridgeMessage, ButtonStyle, FAB_HOME_URL, ListingSelection, PanelBlock, PanelButton,
    PanelFooter, PanelState, Tone,
};
use crate::platform::{EmbeddedWebView, WebViewBounds, WebViewHooks, WebViewMessage};
use crate::state::HubState;
use crate::storage;
use crate::ui::components::{Button, Icon, IconButton, error_note, icon};
use crate::ui::fab_export_panel::{ExportStatusKind, FabExportEvent, FabExportPanel};
use crate::ui::theme::Theme;
use crate::util::ResultExt;
use anyhow::Result;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FontWeight, Hsla, IntoElement, Pixels, Render,
    Subscription, Task, Window, canvas, div, prelude::*, rems,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::BTreeMap;

const ACTION_CLOSE: &str = "close";
const ACTION_FULL_PAGE: &str = "fullPage";
const ACTION_PAGE_DOWNLOAD: &str = "pageDownload";
const PAGE_DOWNLOAD_CLICKED: &str = "clicked";
const ACTION_CONNECT: &str = "connect";
const ACTION_CANCEL_CONNECT: &str = "cancelConnect";
const ACTION_REFRESH: &str = "refresh";
const ACTION_DISCONNECT: &str = "disconnect";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Activity {
    Idle,
    Restoring,
    Connecting { return_url: String },
    SigningIn,
    Loading,
    SigningOut,
}

enum Outcome {
    SignedIn(SignedInLibrary),
    SignedOut,
}

struct ExportEntry {
    asset_id: String,
    panel: Entity<FabExportPanel>,
    _subscriptions: Vec<Subscription>,
}

pub struct FabView {
    state: Entity<HubState>,
    webview: Option<EmbeddedWebView>,
    webview_creation: Option<Task<()>>,
    webview_error: Option<String>,
    bridge_task: Option<Task<()>>,
    visible: bool,
    bounds: Option<WebViewBounds>,
    applied_bounds: Option<WebViewBounds>,
    started: bool,
    activity: Activity,
    account_task: Option<Task<()>>,
    account_error: Option<String>,
    session: Option<FabSession>,
    library: Vec<FabLibraryItem>,
    library_loaded: bool,
    selection: Option<ListingSelection>,
    refreshed_for: Option<String>,
    exports: Vec<ExportEntry>,
    pushed_panel: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl FabView {
    pub fn new(state: Entity<HubState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe(&state, |this, _, cx| {
            for entry in &this.exports {
                entry
                    .panel
                    .update(cx, |panel, cx| panel.refresh_projects(cx));
            }
        })];
        Self {
            state,
            webview: None,
            webview_creation: None,
            webview_error: None,
            bridge_task: None,
            visible: false,
            bounds: None,
            applied_bounds: None,
            started: false,
            activity: Activity::Idle,
            account_task: None,
            account_error: None,
            session: None,
            library: Vec::new(),
            library_loaded: false,
            selection: None,
            refreshed_for: None,
            exports: Vec::new(),
            pushed_panel: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn ensure_started(&mut self, cx: &mut Context<Self>) {
        if self.started {
            return;
        }
        self.started = true;
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        self.run(Activity::Restoring, cx, move || {
            Ok(match fab::restore_library(&data_dir)? {
                Some(library) => Outcome::SignedIn(library),
                None => Outcome::SignedOut,
            })
        });
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if let Some(webview) = &self.webview {
            webview.set_visible(visible).log_err();
        }
    }

    fn sync_webview(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if !self.visible || self.webview_error.is_some() {
            return;
        }
        self.bounds = Some(WebViewBounds {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        });
        if self.webview.is_some() {
            self.apply_bounds();
        } else if self.webview_creation.is_none() {
            self.start_webview(window, cx);
        }
    }

    fn apply_bounds(&mut self) {
        let (Some(webview), Some(bounds)) = (&self.webview, self.bounds) else {
            return;
        };
        if self.applied_bounds != Some(bounds) {
            webview.set_bounds(bounds).log_err();
            self.applied_bounds = Some(bounds);
        }
    }

    fn start_webview(&mut self, window: &Window, cx: &mut Context<Self>) {
        let parent = match HasWindowHandle::window_handle(window) {
            Ok(handle) => handle.as_raw(),
            Err(error) => {
                self.fail_webview(format!("{error}"), cx);
                return;
            }
        };
        let (sender, mut receiver) = mpsc::unbounded::<WebViewMessage>();
        self.bridge_task = Some(cx.spawn(async move |this, cx| {
            while let Some(message) = receiver.next().await {
                if this
                    .update(cx, |view, cx| view.handle_message(message, cx))
                    .is_err()
                {
                    return;
                }
            }
        }));
        self.webview_creation = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(bounds)) = this.read_with(cx, |view, _| view.bounds) else {
                return;
            };
            let hooks = WebViewHooks {
                initialization_script: fab_bridge::INITIALIZATION_SCRIPT,
                on_message: Box::new(move |message| {
                    if sender.unbounded_send(message).is_err() {
                        log::debug!("Fab web view message arrived after the view closed");
                    }
                }),
            };
            let result = Self::create_webview(parent, bounds, hooks);
            this.update(cx, |view, cx| view.finish_webview(result, bounds, cx))
                .log_err();
        }));
    }

    fn create_webview(
        parent: RawWindowHandle,
        bounds: WebViewBounds,
        hooks: WebViewHooks,
    ) -> Result<EmbeddedWebView> {
        let data_directory = storage::app_data_dir()?.join("WebView2");
        EmbeddedWebView::new(parent, FAB_HOME_URL, data_directory, bounds, hooks)
    }

    fn finish_webview(
        &mut self,
        result: Result<EmbeddedWebView>,
        created_bounds: WebViewBounds,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(webview) => {
                if !self.visible {
                    webview.set_visible(false).log_err();
                }
                self.webview = Some(webview);
                self.applied_bounds = Some(created_bounds);
                self.apply_bounds();
                cx.notify();
            }
            Err(error) => {
                log::error!("Cannot open fab.com in the embedded browser: {error:#}");
                self.fail_webview(format!("{error:#}"), cx);
            }
        }
    }

    fn fail_webview(&mut self, message: String, cx: &mut Context<Self>) {
        self.webview_error = Some(message);
        self.bridge_task = None;
        cx.notify();
    }

    fn navigate(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some(webview) = &self.webview else {
            return;
        };
        if let Err(error) = webview.load_url(url) {
            log::warn!("Fab web view navigation failed: {error:#}");
            self.account_error = Some(format!("{error:#}"));
            cx.notify();
        }
    }

    fn handle_message(&mut self, message: WebViewMessage, cx: &mut Context<Self>) {
        match fab_bridge::parse_message(&message.source, &message.body) {
            Some(BridgeMessage::Listing(selection)) => self.select_listing(selection, cx),
            Some(BridgeMessage::ListingDetails {
                id,
                title,
                image_url,
            }) => self.apply_listing_details(&id, title, image_url, cx),
            Some(BridgeMessage::Authorization(page)) => self.receive_authorization(&page, cx),
            Some(BridgeMessage::Ready) => {
                self.pushed_panel = None;
                cx.notify();
            }
            Some(BridgeMessage::Action { action, value }) => {
                self.perform(&action, value.as_deref(), cx)
            }
            None => log::debug!("Ignoring a web view message from {}", message.source),
        }
    }

    fn is_busy(&self) -> bool {
        self.activity != Activity::Idle
    }

    fn run(
        &mut self,
        activity: Activity,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<Outcome> + Send + 'static,
    ) {
        self.activity = activity;
        self.account_error = None;
        let background = cx.background_spawn(async move { job() });
        self.account_task = Some(cx.spawn(async move |this, cx| {
            let result = background.await;
            this.update(cx, |view, cx| view.finish_account(result, cx))
                .log_err();
        }));
        cx.notify();
    }

    fn finish_account(&mut self, result: Result<Outcome>, cx: &mut Context<Self>) {
        self.activity = Activity::Idle;
        self.account_task = None;
        match result {
            Ok(Outcome::SignedIn(library)) => {
                for entry in &self.exports {
                    let session = library.session.clone();
                    entry
                        .panel
                        .update(cx, |panel, _| panel.set_session(session));
                }
                self.session = Some(library.session);
                self.library = library.items;
                self.library_loaded = true;
            }
            Ok(Outcome::SignedOut) => self.forget_account(cx),
            Err(error) => {
                log::warn!("Fab request failed: {error:#}");
                if fab::is_session_expired(&error) {
                    self.forget_account(cx);
                } else {
                    self.account_error = Some(format!("{error:#}"));
                }
            }
        }
        self.ensure_export_panel(cx);
        cx.notify();
    }

    fn forget_account(&mut self, cx: &mut Context<Self>) {
        self.session = None;
        self.library.clear();
        self.library_loaded = false;
        self.refreshed_for = None;
        self.exports
            .retain(|entry| entry.panel.read(cx).is_running());
    }

    fn connect_account(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(webview) = &self.webview else {
            return;
        };
        let return_url = webview
            .url()
            .ok()
            .filter(|url| url.starts_with(fab::FAB_HOST))
            .unwrap_or_else(|| FAB_HOME_URL.to_string());
        self.account_error = None;
        self.activity = Activity::Connecting { return_url };
        self.navigate(&fab::authorization_url(), cx);
        cx.notify();
    }

    fn cancel_connecting(&mut self, cx: &mut Context<Self>) {
        if let Activity::Connecting { return_url } = self.activity.clone() {
            self.activity = Activity::Idle;
            self.navigate(&return_url, cx);
            cx.notify();
        }
    }

    fn receive_authorization(&mut self, page: &str, cx: &mut Context<Self>) {
        let Activity::Connecting { return_url } = self.activity.clone() else {
            log::debug!("Ignoring an Epic authorization page nobody asked for");
            return;
        };
        self.activity = Activity::Idle;
        self.navigate(&return_url, cx);
        let code = match fab::extract_authorization_code(fab_bridge::authorization_payload(page)) {
            Ok(code) => code,
            Err(error) => {
                self.account_error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        self.run(Activity::SigningIn, cx, move || {
            fab::sign_in(&data_dir, &code).map(Outcome::SignedIn)
        });
    }

    fn reload_library(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.is_busy() {
            return;
        }
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        self.run(Activity::Loading, cx, move || {
            fab::load_library(&data_dir, session).map(Outcome::SignedIn)
        });
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.is_busy() {
            return;
        }
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        self.run(Activity::SigningOut, cx, move || {
            fab::sign_out_and_forget(&data_dir, &session).map(|()| Outcome::SignedOut)
        });
    }

    fn selected_item(&self) -> Option<&FabLibraryItem> {
        let selection = self.selection.as_ref()?;
        self.library
            .iter()
            .find(|item| item.listing_id().as_deref() == Some(selection.id.as_str()))
    }

    fn selected_export(&self) -> Option<&ExportEntry> {
        let asset_id = &self.selected_item()?.asset_id;
        self.exports
            .iter()
            .find(|entry| &entry.asset_id == asset_id)
    }

    fn select_listing(&mut self, selection: ListingSelection, cx: &mut Context<Self>) {
        self.selection = Some(selection);
        self.prune_exports(cx);
        self.ensure_export_panel(cx);
        let missing = self.session.is_some()
            && self.library_loaded
            && self.selected_item().is_none()
            && self.refreshed_for.as_deref() != self.selection.as_ref().map(|s| s.id.as_str());
        if missing {
            self.refreshed_for = self
                .selection
                .as_ref()
                .map(|selection| selection.id.clone());
            self.reload_library(cx);
        }
        cx.notify();
    }

    fn apply_listing_details(
        &mut self,
        id: &str,
        title: Option<String>,
        image_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = self
            .selection
            .as_mut()
            .filter(|selection| selection.id == id)
        else {
            return;
        };
        if title.is_some() {
            selection.title = title;
        }
        if image_url.is_some() {
            selection.image_url = image_url;
        }
        cx.notify();
    }

    fn select_item(&mut self, item: &FabLibraryItem, cx: &mut Context<Self>) {
        let Some(id) = item.listing_id() else {
            return;
        };
        self.select_listing(
            ListingSelection {
                id,
                url: item.url.clone(),
                title: Some(item.title.clone()),
                image_url: None,
                downloadable: false,
            },
            cx,
        );
    }

    fn close_panel(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        self.prune_exports(cx);
        cx.notify();
    }

    fn open_full_page(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self
            .selection
            .as_ref()
            .map(|selection| selection.url.clone())
        else {
            return;
        };
        self.close_panel(cx);
        self.navigate(&url, cx);
    }

    fn prune_exports(&mut self, cx: &mut Context<Self>) {
        let selected_asset = self.selected_item().map(|item| item.asset_id.clone());
        self.exports.retain(|entry| {
            let panel = entry.panel.read(cx);
            selected_asset.as_deref() == Some(entry.asset_id.as_str())
                || panel.is_running()
                || panel.status().is_some()
        });
    }

    fn dismiss_export(&mut self, asset_id: &str, cx: &mut Context<Self>) {
        self.exports
            .retain(|entry| entry.asset_id != asset_id || entry.panel.read(cx).is_running());
        cx.notify();
    }

    fn ensure_export_panel(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(item)) = (self.session.clone(), self.selected_item().cloned())
        else {
            return;
        };
        if self
            .exports
            .iter()
            .any(|entry| entry.asset_id == item.asset_id)
        {
            return;
        }
        let state = self.state.clone();
        let asset_id = item.asset_id.clone();
        let panel = cx.new(|cx| FabExportPanel::new(state, item, session, cx));
        let subscriptions = vec![
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe(&panel, |this, _, event: &FabExportEvent, cx| match event {
                FabExportEvent::SessionExpired => {
                    this.session = None;
                    this.library_loaded = false;
                    cx.notify();
                }
                FabExportEvent::Finished => cx.notify(),
            }),
        ];
        self.exports.push(ExportEntry {
            asset_id,
            panel,
            _subscriptions: subscriptions,
        });
    }

    fn render_webview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = self.webview_error.clone() {
            return div()
                .size_full()
                .p_5()
                .child(error_note(theme, error))
                .into_any_element();
        }
        let view = cx.entity().downgrade();
        div()
            .size_full()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        view.update(cx, |view, cx| view.sync_webview(bounds, window, cx))
                            .log_err();
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn perform(&mut self, action: &str, value: Option<&str>, cx: &mut Context<Self>) {
        match action {
            ACTION_CLOSE => self.close_panel(cx),
            ACTION_FULL_PAGE => self.open_full_page(cx),
            ACTION_PAGE_DOWNLOAD => {
                if value == Some(PAGE_DOWNLOAD_CLICKED) {
                    self.close_panel(cx);
                } else {
                    self.open_full_page(cx);
                }
            }
            ACTION_CONNECT => self.connect_account(cx),
            ACTION_CANCEL_CONNECT => self.cancel_connecting(cx),
            ACTION_REFRESH => self.reload_library(cx),
            ACTION_DISCONNECT => self.sign_out(cx),
            _ => {
                if self.selection.is_none() {
                    return;
                }
                if let Some(panel) = self.selected_export().map(|entry| entry.panel.clone()) {
                    panel.update(cx, |panel, cx| panel.perform(action, value, cx));
                }
            }
        }
    }

    fn sync_panel(&mut self, theme: &Theme, cx: &App) {
        let Some(webview) = &self.webview else {
            return;
        };
        let state = self.panel_state(theme, cx);
        let script = fab_bridge::render_script(state.as_ref());
        if self.pushed_panel.as_deref() == Some(script.as_str()) {
            return;
        }
        match webview.evaluate_script(&script) {
            Ok(()) => self.pushed_panel = Some(script),
            Err(error) => log::warn!("Cannot update the Fab panel: {error:#}"),
        }
    }

    fn panel_state(&self, theme: &Theme, cx: &App) -> Option<PanelState> {
        let selection = self.selection.as_ref()?;
        let item = self.selected_item();
        let title = item
            .map(|item| item.title.clone())
            .or_else(|| selection.title.clone())
            .unwrap_or_else(|| tr!("Fab 에셋", "Fab Asset").to_string());
        let mut badges = Vec::new();
        if let Some(item) = item {
            badges.push(item.product_type.label().to_string());
            badges.extend(item.category_name.clone());
            badges.extend(item.engine_range_label().map(|range| format!("UE {range}")));
        }
        let mut blocks = self.panel_blocks(cx);
        if let Some(error) = &self.account_error {
            blocks.push(PanelBlock::note(Tone::Error, error.clone()));
        }
        let footer = self.session.as_ref().map(|session| PanelFooter {
            text: trf!("Epic 계정: {}", "Epic account: {}", session.display_name),
            button: PanelButton::new(
                ACTION_DISCONNECT,
                tr!("연결 해제", "Disconnect"),
                ButtonStyle::Secondary,
            )
            .disabled(self.is_busy()),
        });
        Some(PanelState {
            listing_id: selection.id.clone(),
            title,
            image_url: item
                .and_then(|item| item.thumbnail_url.clone())
                .or_else(|| selection.image_url.clone()),
            badges,
            blocks,
            footer,
            close_label: tr!("닫기 (Esc)", "Close (Esc)").to_string(),
            full_page_label: tr!("전체 페이지로 보기", "Open Full Page").to_string(),
            colors: panel_colors(theme),
        })
    }

    fn panel_blocks(&self, cx: &App) -> Vec<PanelBlock> {
        if let Activity::Connecting { .. } = self.activity {
            return vec![
                PanelBlock::spinner(tr!(
                    "페이지에서 Epic 계정에 로그인하세요…",
                    "Sign in to Epic on the page…"
                )),
                PanelBlock::Buttons {
                    buttons: vec![PanelButton::new(
                        ACTION_CANCEL_CONNECT,
                        tr!("취소", "Cancel"),
                        ButtonStyle::Secondary,
                    )],
                },
            ];
        }
        if let Some(entry) = self.selected_export() {
            return entry.panel.read(cx).blocks(cx);
        }
        match self.activity {
            Activity::Restoring => {
                return vec![PanelBlock::spinner(tr!(
                    "계정 확인 중…",
                    "Checking your account…"
                ))];
            }
            Activity::SigningIn => {
                return vec![PanelBlock::spinner(tr!("로그인 중…", "Signing in…"))];
            }
            Activity::Loading => {
                return vec![PanelBlock::spinner(tr!(
                    "라이브러리를 불러오는 중…",
                    "Loading your library…"
                ))];
            }
            Activity::Idle | Activity::SigningOut | Activity::Connecting { .. } => {}
        }
        if self.session.is_none() {
            return vec![PanelBlock::Card {
                blocks: vec![
                    PanelBlock::Heading {
                        text: tr!("Epic 계정 연결", "Connect Your Epic Account").to_string(),
                        check: false,
                    },
                    PanelBlock::muted(tr!(
                        "연결하면 내 라이브러리의 에셋을 프로젝트로 바로 익스포트할 수 있습니다. 이 화면에서 이미 Fab에 로그인했다면 계정만 고르면 연결됩니다.",
                        "Connect to export assets from your library straight into a project. If you are already signed in to Fab here, just pick your account."
                    )),
                    PanelBlock::note(
                        Tone::Warning,
                        tr!(
                            "Epic Games Launcher가 쓰는 비공개 API를 사용합니다. Epic이 공식 지원하지 않으며 언제든 동작하지 않을 수 있습니다. 로그인 정보는 이 PC의 Windows 계정으로 암호화해 저장합니다.",
                            "This uses the private API the Epic Games Launcher uses. Epic does not support it, and it may stop working at any time. Sign-in data is stored encrypted with this PC's Windows account."
                        ),
                    ),
                    PanelBlock::Buttons {
                        buttons: vec![
                            PanelButton::new(
                                ACTION_CONNECT,
                                tr!("Epic 계정 연결", "Connect Epic Account"),
                                ButtonStyle::Primary,
                            )
                            .disabled(self.is_busy()),
                        ],
                    },
                ],
            }];
        }
        let downloadable = self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.downloadable);
        vec![PanelBlock::Card {
            blocks: vec![
                PanelBlock::Heading {
                    text: tr!(
                        "언리얼 엔진 라이브러리에 없는 에셋",
                        "Not in Your Unreal Engine Library"
                    )
                    .to_string(),
                    check: false,
                },
                PanelBlock::muted(if downloadable {
                    tr!(
                        "언리얼 엔진 포맷이 없는 에셋(FBX·glb 등 전용)입니다. 다운로드를 눌러 포함된 포맷을 내려받으세요.",
                        "This asset has no Unreal Engine format (FBX, glb and similar only). Select Download to get the included formats."
                    )
                } else {
                    tr!(
                        "아직 내 라이브러리에 없거나, 언리얼 엔진 포맷이 없는 에셋(FBX·glb 등 전용)입니다. 라이브러리에 추가했다면 새로 고침하고, 다른 포맷은 전체 페이지에서 내려받으세요.",
                        "It is not in your library yet, or it has no Unreal Engine format (FBX, glb and similar only). If you just added it, refresh; download other formats from the full page."
                    )
                }),
                PanelBlock::Buttons {
                    buttons: vec![
                        if downloadable {
                            PanelButton::new(
                                ACTION_PAGE_DOWNLOAD,
                                tr!("다운로드", "Download"),
                                ButtonStyle::Primary,
                            )
                        } else {
                            PanelButton::new(
                                ACTION_FULL_PAGE,
                                tr!("전체 페이지로 보기", "Open Full Page"),
                                ButtonStyle::Primary,
                            )
                        },
                        PanelButton::new(
                            ACTION_REFRESH,
                            tr!("새로 고침", "Refresh"),
                            ButtonStyle::Secondary,
                        )
                        .disabled(self.is_busy()),
                    ],
                },
            ],
        }]
    }

    fn render_downloads(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selected_asset = self.selected_item().map(|item| item.asset_id.as_str());
        let rows: Vec<AnyElement> = self
            .exports
            .iter()
            .enumerate()
            .filter(|(_, entry)| selected_asset != Some(entry.asset_id.as_str()))
            .filter_map(|(index, entry)| {
                let panel = entry.panel.read(cx);
                let (message, kind) = panel.status()?;
                let running = panel.is_running();
                let item = panel.item().clone();
                let asset_id = entry.asset_id.clone();
                let color = match kind {
                    ExportStatusKind::Running => theme.text_muted,
                    ExportStatusKind::Succeeded => theme.success,
                    ExportStatusKind::Failed => theme.danger,
                };
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .h(rems(2.25))
                        .child(icon(
                            if running { Icon::Download } else { Icon::Check },
                            0.9,
                            color,
                        ))
                        .child(
                            div()
                                .w(rems(14.0))
                                .flex_none()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(color)
                                .child(message),
                        )
                        .child(
                            Button::new(("fab-download-show", index), tr!("보기", "Show"))
                                .ghost()
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.select_item(&item, cx)),
                                ),
                        )
                        .when(!running, |this| {
                            this.child(
                                IconButton::new(("fab-download-dismiss", index), Icon::Close)
                                    .size(0.75)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.dismiss_export(&asset_id, cx)
                                    })),
                            )
                        })
                        .into_any_element(),
                )
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .px_4()
                .py_1()
                .bg(theme.sidebar)
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .children(rows)
                .into_any_element(),
        )
    }
}

impl Render for FabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        self.sync_panel(&theme, cx);
        let downloads = self.render_downloads(&theme, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_webview(&theme, cx)),
            )
            .children(downloads)
    }
}

fn css_color(color: Hsla) -> String {
    format!(
        "hsla({:.1}, {:.1}%, {:.1}%, {:.3})",
        color.h * 360.0,
        color.s * 100.0,
        color.l * 100.0,
        color.a
    )
}

fn panel_colors(theme: &Theme) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("background", css_color(theme.sidebar)),
        ("surface", css_color(theme.surface)),
        ("elevated", css_color(theme.elevated)),
        ("border", css_color(theme.border)),
        ("border-strong", css_color(theme.border_strong)),
        ("text", css_color(theme.text)),
        ("muted", css_color(theme.text_muted)),
        ("hover", css_color(theme.hover)),
        ("input", css_color(theme.input)),
        ("accent", css_color(theme.accent)),
        ("accent-text", css_color(theme.accent_text)),
        ("danger", css_color(theme.danger)),
        ("warning", css_color(theme.warning)),
        ("success", css_color(theme.success)),
    ])
}
