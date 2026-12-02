use crate::platform::{EmbeddedWebView, WebViewBounds};
use crate::storage;
use crate::ui::components::error_note;
use crate::ui::theme::Theme;
use crate::util::ResultExt;
use anyhow::Result;
use gpui::{Bounds, Context, IntoElement, Pixels, Render, Task, Window, canvas, div, prelude::*};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const FAB_HOME_URL: &str = "https://www.fab.com/";

#[derive(Default)]
pub struct FabWebView {
    webview: Option<EmbeddedWebView>,
    creation: Option<Task<()>>,
    error: Option<String>,
    visible: bool,
    bounds: Option<WebViewBounds>,
    applied_bounds: Option<WebViewBounds>,
}

impl FabWebView {
    pub fn new() -> Self {
        Self::default()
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

    fn sync(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if !self.visible || self.error.is_some() {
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
        } else if self.creation.is_none() {
            self.start_creation(window, cx);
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

    fn start_creation(&mut self, window: &Window, cx: &mut Context<Self>) {
        let parent = match HasWindowHandle::window_handle(window) {
            Ok(handle) => handle.as_raw(),
            Err(error) => {
                self.fail(format!("{error}"), cx);
                return;
            }
        };
        self.creation = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(bounds)) = this.read_with(cx, |view, _| view.bounds) else {
                return;
            };
            let result = Self::create(parent, bounds);
            this.update(cx, |view, cx| view.finish_creation(result, bounds, cx))
                .log_err();
        }));
    }

    fn create(parent: RawWindowHandle, bounds: WebViewBounds) -> Result<EmbeddedWebView> {
        let data_directory = storage::app_data_dir()?.join("WebView2");
        EmbeddedWebView::new(parent, FAB_HOME_URL, data_directory, bounds)
    }

    fn finish_creation(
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
            }
            Err(error) => {
                log::error!("Cannot open fab.com in the embedded browser: {error:#}");
                self.fail(format!("{error:#}"), cx);
            }
        }
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }
}

impl Render for FabWebView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if let Some(error) = self.error.clone() {
            return div()
                .size_full()
                .p_5()
                .child(error_note(&theme, error))
                .into_any_element();
        }
        let view = cx.entity().downgrade();
        div()
            .size_full()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        view.update(cx, |view, cx| view.sync(bounds, window, cx))
                            .log_err();
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            )
            .into_any_element()
    }
}
