use crate::fab::{self, FabLibraryItem, FabSession, ProductType, SignedInLibrary};
use crate::state::HubState;
use crate::ui::components::{
    Button, Icon, IconButton, badge, error_note, icon, spinner_text, vertical_scrollbar,
    warning_note,
};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::theme::Theme;
use crate::util::ResultExt;
use anyhow::Result;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, Hsla, IntoElement, ObjectFit, Pixels,
    Render, ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window, canvas, div, hsla,
    img, prelude::*, px, rems, uniform_list,
};
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

const MAX_THUMBNAIL_DOWNLOADS: usize = 6;
const CARD_MIN_WIDTH_REMS: f32 = 15.0;
const CARD_GAP_REMS: f32 = 0.75;
const SCROLLBAR_GUTTER_REMS: f32 = 0.75;
const THUMBNAIL_ASPECT_RATIO: f32 = 16.0 / 9.0;

enum Thumbnail {
    Loading { _task: Task<()> },
    Ready(PathBuf),
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Activity {
    Idle,
    Restoring,
    SigningIn,
    Loading,
    SigningOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LibraryLayout {
    Grid,
    List,
}

enum Outcome {
    SignedIn(SignedInLibrary),
    SignedOut,
}

pub enum FabEvent {
    AddToProject {
        item: FabLibraryItem,
        session: FabSession,
    },
}

pub struct FabView {
    state: Entity<HubState>,
    started: bool,
    activity: Activity,
    session: Option<FabSession>,
    items: Vec<FabLibraryItem>,
    visible: Vec<usize>,
    type_counts: Vec<(ProductType, usize)>,
    selected_type: Option<ProductType>,
    query: String,
    error: Option<String>,
    code_input: Entity<TextInput>,
    search: Entity<TextInput>,
    scroll_handle: UniformListScrollHandle,
    grid_width: Pixels,
    layout: LibraryLayout,
    task: Option<Task<()>>,
    thumbnails: HashMap<String, Thumbnail>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FabEvent> for FabView {}

impl FabView {
    pub fn new(state: Entity<HubState>, cx: &mut Context<Self>) -> Self {
        let code_input = cx.new(|cx| {
            TextInput::new(
                || {
                    tr!(
                        "로그인 페이지 내용을 붙여넣으세요",
                        "Paste the sign-in page contents"
                    )
                    .into()
                },
                cx,
            )
        });
        let search = cx.new(|cx| {
            TextInput::new(
                || tr!("제목 또는 분류 검색", "Search titles or categories").into(),
                cx,
            )
        });
        let subscriptions = vec![
            cx.subscribe(
                &code_input,
                |_, _, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed => cx.notify(),
                },
            ),
            cx.subscribe(
                &search,
                |this, search, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed => {
                        this.query = search.read(cx).text().trim().to_lowercase();
                        this.recompute_visible(cx);
                        this.scroll_to_top();
                    }
                },
            ),
        ];
        Self {
            state,
            started: false,
            activity: Activity::Idle,
            session: None,
            items: Vec::new(),
            visible: Vec::new(),
            type_counts: Vec::new(),
            selected_type: None,
            query: String::new(),
            error: None,
            code_input,
            search,
            scroll_handle: UniformListScrollHandle::new(),
            grid_width: px(0.),
            layout: LibraryLayout::List,
            task: None,
            thumbnails: HashMap::new(),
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
        self.error = None;
        let background = cx.background_spawn(async move { job() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = background.await;
            this.update(cx, |view, cx| view.finish(result, cx))
                .log_err();
        }));
        cx.notify();
    }

    fn finish(&mut self, result: Result<Outcome>, cx: &mut Context<Self>) {
        self.activity = Activity::Idle;
        self.task = None;
        match result {
            Ok(Outcome::SignedIn(library)) => {
                self.session = Some(library.session);
                self.items = library.items;
                self.code_input
                    .update(cx, |input, cx| input.set_text("", cx));
            }
            Ok(Outcome::SignedOut) => self.clear_library(),
            Err(error) => {
                if fab::is_session_expired(&error) {
                    self.clear_library();
                }
                log::warn!("Fab request failed: {error:#}");
                self.error = Some(format!("{error:#}"));
            }
        }
        self.recompute_visible(cx);
    }

    fn clear_library(&mut self) {
        self.session = None;
        self.items.clear();
    }

    fn matches_query(&self, item: &FabLibraryItem) -> bool {
        self.query.is_empty()
            || item.title.to_lowercase().contains(&self.query)
            || item
                .category_name
                .as_ref()
                .is_some_and(|name| name.to_lowercase().contains(&self.query))
    }

    fn recompute_visible(&mut self, cx: &mut Context<Self>) {
        self.type_counts = ProductType::ALL
            .iter()
            .map(|product_type| {
                let count = self
                    .items
                    .iter()
                    .filter(|item| item.product_type == *product_type)
                    .count();
                (*product_type, count)
            })
            .filter(|(_, count)| *count > 0)
            .collect();
        if self.selected_type.is_some_and(|selected| {
            !self
                .type_counts
                .iter()
                .any(|(product_type, _)| *product_type == selected)
        }) {
            self.selected_type = None;
        }
        self.visible = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                self.selected_type
                    .is_none_or(|product_type| item.product_type == product_type)
                    && self.matches_query(item)
            })
            .map(|(index, _)| index)
            .collect();
        cx.notify();
    }

    fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        self.layout = match self.layout {
            LibraryLayout::Grid => LibraryLayout::List,
            LibraryLayout::List => LibraryLayout::Grid,
        };
        self.scroll_to_top();
        cx.notify();
    }

    fn scroll_to_top(&self) {
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn select_type(&mut self, product_type: Option<ProductType>, cx: &mut Context<Self>) {
        self.selected_type = product_type;
        self.recompute_visible(cx);
        self.scroll_to_top();
    }

    fn render_filter_chip(
        &self,
        index: usize,
        label: &'static str,
        count: usize,
        filter: Option<ProductType>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected_type == filter;
        let hover = theme.hover;
        div()
            .id(("fab-filter", index))
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(rems(1.75))
            .px_2p5()
            .rounded_full()
            .border_1()
            .border_color(if selected {
                theme.accent
            } else {
                theme.border_strong
            })
            .bg(if selected {
                theme.selected
            } else {
                theme.elevated
            })
            .text_xs()
            .cursor_pointer()
            .when(!selected, |this| this.hover(move |style| style.bg(hover)))
            .when_some(filter, |this, product_type| {
                this.child(
                    div()
                        .size(rems(0.5))
                        .rounded_full()
                        .bg(product_type_color(product_type, theme)),
                )
            })
            .child(label)
            .child(div().text_color(theme.text_muted).child(count.to_string()))
            .on_click(cx.listener(move |this, _, _, cx| this.select_type(filter, cx)))
            .into_any_element()
    }

    fn render_filters(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut chips =
            vec![self.render_filter_chip(0, tr!("전체", "All"), self.items.len(), None, theme, cx)];
        for (position, (product_type, count)) in self.type_counts.iter().enumerate() {
            chips.push(self.render_filter_chip(
                position + 1,
                product_type.label(),
                *count,
                Some(*product_type),
                theme,
                cx,
            ));
        }
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap_1p5()
            .px_5()
            .pb_3()
            .children(chips)
            .into_any_element()
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let code = match fab::extract_authorization_code(self.code_input.read(cx).text()) {
            Ok(code) => code,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        self.run(Activity::SigningIn, cx, move || {
            fab::sign_in(&data_dir, &code).map(Outcome::SignedIn)
        });
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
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

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let signed_in = self.session.is_some();
        let has_query = !self.query.is_empty();
        let busy = self.is_busy();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_5()
            .pt_5()
            .pb_4()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("Fab 라이브러리", "Fab Library")),
            )
            .child(badge(tr!("실험적", "Experimental"), theme.warning))
            .child(div().flex_1())
            .when(self.activity == Activity::Loading, |this| {
                this.child(spinner_text(theme, tr!("불러오는 중…", "Loading…")))
            })
            .when(signed_in, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w(rems(15.0))
                        .child(icon(Icon::Search, 0.95, theme.text_muted))
                        .child(self.search.clone())
                        .when(has_query, |this| {
                            this.child(
                                IconButton::new("fab-clear-search", Icon::Close)
                                    .size(0.75)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search.update(cx, |search, cx| search.set_text("", cx))
                                    })),
                            )
                        }),
                )
                .child(
                    IconButton::new("fab-reload", Icon::Refresh)
                        .tooltip(tr!("새로 고침", "Refresh"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .child(
                    IconButton::new(
                        "fab-toggle-layout",
                        match self.layout {
                            LibraryLayout::Grid => Icon::ViewList,
                            LibraryLayout::List => Icon::ViewGrid,
                        },
                    )
                    .tooltip(match self.layout {
                        LibraryLayout::Grid => tr!("리스트형으로 보기", "Show as List"),
                        LibraryLayout::List => tr!("카드형으로 보기", "Show as Cards"),
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_layout(cx))),
                )
                .child(
                    Button::new("fab-sign-out", tr!("로그아웃", "Sign Out"))
                        .ghost()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
                )
            })
            .into_any_element()
    }

    fn render_sign_in(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.is_busy();
        let has_code = !self.code_input.read(cx).text().trim().is_empty();
        let step = |number: &'static str, text: &'static str| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(rems(1.4))
                        .rounded_full()
                        .bg(theme.selected)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(number),
                )
                .child(div().flex_1().min_w_0().pt_0p5().child(text))
        };
        div()
            .id("fab-sign-in")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .items_center()
            .overflow_y_scroll()
            .px_5()
            .pb_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .w(rems(36.0))
                    .max_w_full()
                    .mt_4()
                    .p_5()
                    .rounded_lg()
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("Epic 계정으로 로그인", "Sign in with Epic")),
                    )
                    .child(div().text_sm().text_color(theme.text_muted).child(tr!(
                        "로그인하면 Fab에서 보유한 언리얼 엔진 에셋 목록을 Epic Games Launcher 없이 볼 수 있습니다.",
                        "Sign in to see the Unreal Engine assets you own on Fab without the Epic Games Launcher."
                    )))
                    .child(warning_note(
                        theme,
                        tr!(
                            "이 기능은 Epic Games Launcher가 쓰는 비공개 API를 사용합니다. Epic이 공식 지원하지 않으며 언제든 동작하지 않을 수 있습니다. 로그인 정보는 이 PC의 Windows 계정으로 암호화해 저장합니다.",
                            "This feature uses the private API the Epic Games Launcher uses. Epic does not support it, and it may stop working at any time. Sign-in data is stored encrypted with this PC's Windows account."
                        ),
                    ))
                    .child(step(
                        "1",
                        tr!(
                            "Epic 로그인 페이지를 열고 로그인합니다. 로그인이 끝나면 JSON 텍스트가 표시됩니다.",
                            "Open the Epic sign-in page and sign in. A page of JSON text appears when you finish."
                        ),
                    ))
                    .child(
                        div().flex().pl(rems(1.9)).child(
                            Button::new(
                                "fab-open-login",
                                tr!("Epic 로그인 페이지 열기", "Open Epic Sign-in Page"),
                            )
                            .on_click(|_, _, cx| cx.open_url(&fab::authorization_url())),
                        ),
                    )
                    .child(step(
                        "2",
                        tr!(
                            "표시된 내용 전체(또는 authorizationCode 값)를 복사해 아래에 붙여넣습니다. 이 코드는 몇 분 뒤 만료되며 다른 사람과 공유하면 안 됩니다.",
                            "Copy everything shown (or the authorizationCode value) and paste it below. The code expires in a few minutes and must not be shared."
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pl(rems(1.9))
                            .child(div().flex_1().min_w_0().child(self.code_input.clone()))
                            .child(
                                Button::new("fab-sign-in-button", tr!("로그인", "Sign In"))
                                    .primary()
                                    .disabled(busy || !has_code)
                                    .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx))),
                            ),
                    )
                    .when(self.activity == Activity::SigningIn, |this| {
                        this.child(spinner_text(theme, tr!("로그인 중…", "Signing in…")))
                    })
                    .when_some(self.error.clone(), |this, error| {
                        this.child(error_note(theme, error))
                    }),
            )
            .into_any_element()
    }

    fn render_message(
        &self,
        theme: &Theme,
        title: &'static str,
        detail: Option<&'static str>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(icon(Icon::Cube, 3.5, theme.text_disabled))
            .child(
                div()
                    .mt_2()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when_some(detail, |this, detail| {
                this.child(div().text_sm().text_color(theme.text_muted).child(detail))
            })
            .into_any_element()
    }

    fn add_to_project(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(item), Some(session)) = (self.items.get(index), self.session.as_ref()) else {
            return;
        };
        cx.emit(FabEvent::AddToProject {
            item: item.clone(),
            session: session.clone(),
        });
    }

    fn request_thumbnails(&mut self, positions: Range<usize>, cx: &mut Context<Self>) {
        let wanted: Vec<String> = positions
            .filter_map(|position| self.visible.get(position))
            .filter_map(|index| self.items.get(*index)?.thumbnail_url.clone())
            .collect();
        for url in wanted {
            let loading = self
                .thumbnails
                .values()
                .filter(|thumbnail| matches!(thumbnail, Thumbnail::Loading { .. }))
                .count();
            if loading >= MAX_THUMBNAIL_DOWNLOADS {
                return;
            }
            if self.thumbnails.contains_key(&url) {
                continue;
            }
            let task = {
                let data_dir = self.state.read(cx).data_dir().to_path_buf();
                let background_url = url.clone();
                let download = cx.background_spawn(async move {
                    fab::cached_thumbnail(&data_dir, &background_url)
                });
                let finished_url = url.clone();
                cx.spawn(async move |this, cx| {
                    let result = download.await;
                    this.update(cx, |view, cx| {
                        view.finish_thumbnail(finished_url, result, cx)
                    })
                    .log_err();
                })
            };
            self.thumbnails
                .insert(url, Thumbnail::Loading { _task: task });
        }
    }

    fn finish_thumbnail(&mut self, url: String, result: Result<PathBuf>, cx: &mut Context<Self>) {
        let thumbnail = match result {
            Ok(path) => Thumbnail::Ready(path),
            Err(error) => {
                log::warn!("Fab thumbnail failed: {error:#}");
                Thumbnail::Failed
            }
        };
        self.thumbnails.insert(url, thumbnail);
        cx.notify();
    }

    fn thumbnail_path(&self, item: &FabLibraryItem) -> Option<PathBuf> {
        match self.thumbnails.get(item.thumbnail_url.as_ref()?)? {
            Thumbnail::Ready(path) => Some(path.clone()),
            Thumbnail::Loading { .. } | Thumbnail::Failed => None,
        }
    }

    fn render_row(
        &self,
        position: usize,
        index: usize,
        item: &FabLibraryItem,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let installable = (item.is_asset_pack() || item.is_plugin())
            && !item.project_versions.is_empty()
            && !item.asset_namespace.is_empty();
        let type_color = product_type_color(item.product_type, theme);
        let details = [
            item.category_name.clone(),
            item.engine_range_label().map(|range| format!("UE {range}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let url = item.url.clone();
        let thumbnail = self.thumbnail_path(item);
        div()
            .id(("fab-row", position))
            .flex()
            .w_full()
            .items_center()
            .gap_3()
            .pl_4()
            .pr(rems(1.5))
            .h(rems(3.75))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(rems(4.5))
                    .h(rems(2.5))
                    .rounded_md()
                    .overflow_hidden()
                    .bg(theme.elevated)
                    .border_1()
                    .border_color(theme.border)
                    .map(|this| match thumbnail {
                        Some(path) => {
                            this.child(img(path).size_full().object_fit(ObjectFit::Cover))
                        }
                        None => this.child(icon(Icon::Cube, 1.3, theme.text_muted)),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(badge(item.product_type.label(), type_color))
                            .when(!details.is_empty(), |this| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(details),
                                )
                            }),
                    ),
            )
            .when(!url.is_empty(), |this| {
                this.child(
                    Button::new(
                        ("fab-open-listing", position),
                        tr!("Fab에서 보기", "View on Fab"),
                    )
                    .ghost()
                    .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            })
            .when(installable, |this| {
                this.child(
                    Button::new(
                        ("fab-add-to-project", position),
                        tr!("프로젝트에 추가", "Add to Project"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.add_to_project(index, cx))),
                )
            })
            .into_any_element()
    }

    fn render_list_rows(
        &mut self,
        range: Range<usize>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.request_thumbnails(range.clone(), cx);
        range
            .filter_map(|position| {
                let index = *self.visible.get(position)?;
                let item = self.items.get(index)?;
                Some(self.render_row(position, index, item, theme, cx))
            })
            .collect()
    }

    fn set_grid_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        if self.grid_width != width {
            self.grid_width = width;
            cx.notify();
        }
    }

    fn grid_layout(&self, rem_size: Pixels) -> GridLayout {
        GridLayout::new(f32::from(self.grid_width), f32::from(rem_size))
    }

    fn render_card(
        &self,
        position: usize,
        index: usize,
        item: &FabLibraryItem,
        thumbnail_height: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let installable = (item.is_asset_pack() || item.is_plugin())
            && !item.project_versions.is_empty()
            && !item.asset_namespace.is_empty();
        let type_color = product_type_color(item.product_type, theme);
        let details = [
            item.category_name.clone(),
            item.engine_range_label().map(|range| format!("UE {range}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let url = item.url.clone();
        let thumbnail = self.thumbnail_path(item);
        let hover_border = theme.border_strong;
        div()
            .id(("fab-card", position))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .rounded_lg()
            .overflow_hidden()
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .hover(move |style| style.border_color(hover_border))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .h(px(thumbnail_height))
                    .overflow_hidden()
                    .bg(theme.elevated)
                    .map(|this| match thumbnail {
                        Some(path) => {
                            this.child(img(path).size_full().object_fit(ObjectFit::Cover))
                        }
                        None => this.child(icon(Icon::Cube, 2.5, theme.text_disabled)),
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_3()
                    .pr_2()
                    .py_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(badge(item.product_type.label(), type_color))
                                    .when(!details.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(theme.text_muted)
                                                .truncate()
                                                .child(details),
                                        )
                                    }),
                            ),
                    )
                    .when(!url.is_empty(), |this| {
                        this.child(
                            IconButton::new(("fab-open-listing", position), Icon::ExternalLink)
                                .tooltip(tr!("Fab에서 보기", "View on Fab"))
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when(installable, |this| {
                        this.child(
                            IconButton::new(("fab-add-to-project", position), Icon::Download)
                                .tooltip(tr!("프로젝트에 추가", "Add to Project"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.add_to_project(index, cx)
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_grid_rows(
        &mut self,
        rows: Range<usize>,
        layout: GridLayout,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let columns = layout.columns;
        self.request_thumbnails(rows.start * columns..rows.end * columns, cx);
        rows.map(|row| {
            let first = row * columns;
            let mut cards: Vec<AnyElement> = (first..first + columns)
                .filter_map(|position| {
                    let index = *self.visible.get(position)?;
                    let item = self.items.get(index)?;
                    Some(self.render_card(
                        position,
                        index,
                        item,
                        layout.thumbnail_height,
                        theme,
                        cx,
                    ))
                })
                .collect();
            while cards.len() < columns {
                cards.push(div().flex_1().min_w_0().into_any_element());
            }
            div()
                .flex()
                .w_full()
                .gap(rems(CARD_GAP_REMS))
                .pr(rems(SCROLLBAR_GUTTER_REMS))
                .pb(rems(CARD_GAP_REMS))
                .children(cards)
                .into_any_element()
        })
        .collect()
    }

    fn render_library(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.items.is_empty() {
            return if self.is_busy() {
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(spinner_text(
                        theme,
                        tr!("라이브러리 불러오는 중…", "Loading library…"),
                    ))
                    .into_any_element()
            } else {
                self.render_message(
                    theme,
                    tr!(
                        "보유한 언리얼 엔진 에셋이 없습니다",
                        "No Unreal Engine assets owned"
                    ),
                    Some(tr!(
                        "Fab에서 에셋을 라이브러리에 추가한 뒤 새로 고침하세요.",
                        "Add assets to your library on Fab, then refresh."
                    )),
                )
            };
        }
        if self.visible.is_empty() {
            return self.render_message(
                theme,
                tr!("검색 결과가 없습니다", "No matching assets"),
                None,
            );
        }
        match self.layout {
            LibraryLayout::Grid => self.render_grid(theme, window, cx),
            LibraryLayout::List => self.render_list(theme, cx),
        }
    }

    fn render_list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let row_count = self.visible.len();
        let scroll = self.scroll_handle.0.borrow().base_handle.clone();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mx_5()
            .mb_5()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .overflow_hidden()
            .child(
                uniform_list(
                    "fab-library-list",
                    row_count,
                    cx.processor(move |this, range: Range<usize>, _window, cx| {
                        let theme = Theme::of(cx);
                        this.render_list_rows(range, &theme, cx)
                    }),
                )
                .track_scroll(self.scroll_handle.clone())
                .flex_1(),
            )
            .child(vertical_scrollbar("fab-library-scrollbar", &scroll, theme))
            .into_any_element()
    }

    fn render_grid(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let columns = self.grid_layout(window.rem_size()).columns;
        let row_count = self.visible.len().div_ceil(columns);
        let scroll = self.scroll_handle.0.borrow().base_handle.clone();
        let view = cx.entity().downgrade();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .ml_5()
            .mr_2()
            .child(
                canvas(
                    move |bounds, _, cx| {
                        view.update(cx, |view, cx| view.set_grid_width(bounds.size.width, cx))
                            .log_err();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                uniform_list(
                    "fab-library-grid",
                    row_count,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let theme = Theme::of(cx);
                        let layout = this.grid_layout(window.rem_size());
                        this.render_grid_rows(range, layout, &theme, cx)
                    }),
                )
                .track_scroll(self.scroll_handle.clone())
                .flex_1(),
            )
            .child(vertical_scrollbar("fab-library-scrollbar", &scroll, theme))
            .into_any_element()
    }

    fn render_account_bar(&self, session: &FabSession, theme: &Theme) -> impl IntoElement {
        let count = self.items.len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_5()
            .pb_3()
            .text_sm()
            .text_color(theme.text_muted)
            .child(trf!(
                "{} 계정 · 언리얼 엔진 에셋 {count}개",
                "{} · {count} Unreal Engine assets",
                session.display_name
            ))
    }
}

impl Render for FabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let header = self.render_header(&theme, cx);
        let body: AnyElement = match (&self.session, self.activity) {
            (None, Activity::Restoring) => div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(spinner_text(
                    &theme,
                    tr!("저장된 로그인 확인 중…", "Checking saved sign-in…"),
                ))
                .into_any_element(),
            (None, _) => self.render_sign_in(&theme, cx),
            (Some(session), _) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.render_account_bar(session, &theme))
                .when(!self.items.is_empty(), |this| {
                    this.child(self.render_filters(&theme, cx))
                })
                .when_some(self.error.clone(), |this, error| {
                    this.child(div().px_5().pb_3().child(error_note(&theme, error)))
                })
                .child(self.render_library(&theme, window, cx))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(theme.text)
            .child(header)
            .child(body)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GridLayout {
    columns: usize,
    thumbnail_height: f32,
}

impl GridLayout {
    fn new(width: f32, rem_size: f32) -> Self {
        let gap = CARD_GAP_REMS * rem_size;
        let usable = (width - SCROLLBAR_GUTTER_REMS * rem_size).max(0.0);
        let min_card = CARD_MIN_WIDTH_REMS * rem_size;
        let fitting = ((usable + gap) / (min_card + gap)).floor();
        let columns = if fitting >= 1.0 { fitting as usize } else { 1 };
        let card_width = (usable - gap * (columns - 1) as f32) / columns as f32;
        Self {
            columns,
            thumbnail_height: (card_width / THUMBNAIL_ASPECT_RATIO).max(0.0),
        }
    }
}

fn product_type_color(product_type: ProductType, theme: &Theme) -> Hsla {
    let hue = match product_type {
        ProductType::ThreeD => 212.0,
        ProductType::MaterialsAndTextures => 28.0,
        ProductType::SpritesAndFlipbooks => 268.0,
        ProductType::Hdri => 188.0,
        ProductType::Animation => 340.0,
        ProductType::Audio => 300.0,
        ProductType::Vfx => 48.0,
        ProductType::Ui => 160.0,
        ProductType::GameSystem => 125.0,
        ProductType::GameTemplate => 8.0,
        ProductType::ToolAndPlugin => 90.0,
        ProductType::TutorialsAndExamples => 235.0,
        ProductType::Other => return theme.text_muted,
    };
    let lightness = if theme.is_dark { 0.66 } else { 0.42 };
    hsla(hue / 360.0, 0.62, lightness, 1.0)
}
