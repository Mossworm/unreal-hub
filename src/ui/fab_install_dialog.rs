use crate::fab::{self, FabLibraryItem, FabProjectVersion, FabSession};
use crate::fab_install::{
    Conflict, InstallKind, InstallOutcome, InstallProgress, InstallRequest, InstallStage, install,
};
use crate::projects::{ProjectPresence, ProjectRow};
use crate::state::{HubState, ToastKind};
use crate::ui::components::{
    Button, Radio, dialog_body, dialog_footer, dialog_frame, error_note, section_label,
    spinner_text, warning_note,
};
use crate::ui::dialogs::DialogEvent;
use crate::ui::theme::Theme;
use crate::unreal::EngineVersion;
use crate::util::{ResultExt, format_bytes};
use anyhow::Result;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, Render, Task, Window, div,
    prelude::*, relative, rems,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Choosing,
    Conflicts(Conflict),
    Running(InstallProgress),
    Cancelling,
}

pub struct FabInstallDialog {
    state: Entity<HubState>,
    session: FabSession,
    item: FabLibraryItem,
    kind: InstallKind,
    projects: Vec<ProjectRow>,
    selected_project: Option<String>,
    selected_version: Option<usize>,
    version_picked: bool,
    phase: Phase,
    error: Option<String>,
    close_when_stopped: bool,
    cancel: Option<Arc<AtomicBool>>,
    task: Option<Task<()>>,
}

impl EventEmitter<DialogEvent> for FabInstallDialog {}

fn project_version(row: &ProjectRow) -> Option<EngineVersion> {
    row.version_sort_key
}

fn supports(version: &FabProjectVersion, engine: Option<EngineVersion>) -> bool {
    engine.is_some_and(|engine| version.supports(engine.major, engine.minor))
}

impl FabInstallDialog {
    pub fn new(
        state: Entity<HubState>,
        item: FabLibraryItem,
        session: FabSession,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut projects: Vec<ProjectRow> = state
            .read(cx)
            .rows
            .iter()
            .filter(|row| row.presence == ProjectPresence::Present)
            .cloned()
            .collect();
        projects.sort_by(|left, right| {
            right
                .last_opened
                .cmp(&left.last_opened)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        let selected_project = projects
            .iter()
            .find(|row| {
                item.project_versions
                    .iter()
                    .any(|version| supports(version, project_version(row)))
            })
            .or_else(|| projects.first())
            .map(|row| row.key.clone());
        let kind = if item.is_plugin() {
            InstallKind::Plugin
        } else {
            InstallKind::AssetPack
        };
        let mut dialog = Self {
            state,
            session,
            item,
            kind,
            projects,
            selected_project,
            selected_version: None,
            version_picked: false,
            phase: Phase::Choosing,
            error: None,
            close_when_stopped: false,
            cancel: None,
            task: None,
        };
        dialog.selected_version = dialog.suggested_version();
        dialog
    }

    fn selected_row(&self) -> Option<&ProjectRow> {
        let key = self.selected_project.as_deref()?;
        self.projects.iter().find(|row| row.key == key)
    }

    fn suggested_version(&self) -> Option<usize> {
        let engine = self.selected_row().and_then(project_version);
        let versions = &self.item.project_versions;
        versions
            .iter()
            .rposition(|version| supports(version, engine))
            .or_else(|| versions.len().checked_sub(1))
    }

    fn select_project(&mut self, key: String, cx: &mut Context<Self>) {
        self.selected_project = Some(key);
        if !self.version_picked {
            self.selected_version = self.suggested_version();
        }
        self.phase = Phase::Choosing;
        self.error = None;
        cx.notify();
    }

    fn select_version(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_version = Some(index);
        self.version_picked = true;
        self.phase = Phase::Choosing;
        self.error = None;
        cx.notify();
    }

    fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running(_) | Phase::Cancelling)
    }

    fn can_start(&self) -> bool {
        !self.is_running() && self.selected_row().is_some() && self.selected_version.is_some()
    }

    pub fn confirm(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let overwrite = matches!(self.phase, Phase::Conflicts(_));
        self.start(overwrite, cx);
    }

    pub fn request_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_running() {
            return true;
        }
        self.close_when_stopped = true;
        self.stop(cx);
        false
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.request_close(cx) {
            cx.emit(DialogEvent::Close);
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
            self.phase = Phase::Cancelling;
            cx.notify();
        }
    }

    fn start(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        if !self.can_start() {
            return;
        }
        let (Some(row), Some(version)) = (
            self.selected_row(),
            self.selected_version
                .and_then(|index| self.item.project_versions.get(index)),
        ) else {
            return;
        };
        let Some(project_dir) = row.path.parent().map(PathBuf::from) else {
            self.error = Some(
                tr!(
                    "프로젝트 폴더를 찾을 수 없습니다",
                    "The project folder cannot be found"
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let request = InstallRequest {
            kind: self.kind,
            session: self.session.clone(),
            asset_id: self.item.asset_id.clone(),
            namespace: self.item.asset_namespace.clone(),
            artifact_id: version.artifact_id.clone(),
            project_dir,
            overwrite,
        };
        let project_name = row.name.clone();
        let data_dir = self.state.read(cx).data_dir().to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let (progress_sender, mut progress_receiver) = mpsc::unbounded::<InstallProgress>();
        let (result_sender, result_receiver) = oneshot::channel::<Result<InstallOutcome>>();
        let worker_cancel = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("fab-install".into())
            .spawn(move || {
                let report = move |progress: InstallProgress| {
                    if progress_sender.unbounded_send(progress).is_err() {
                        log::debug!("Fab install progress receiver closed");
                    }
                };
                let result = install(&data_dir, request, &worker_cancel, &report);
                if result_sender.send(result).is_err() {
                    log::debug!("Fab install finished after the dialog closed");
                }
            });
        if let Err(error) = spawned {
            self.error = Some(format!("{error}"));
            cx.notify();
            return;
        }
        self.cancel = Some(cancel);
        self.error = None;
        self.phase = Phase::Running(InstallProgress::preparing());
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Some(progress) = progress_receiver.next().await {
                let updated = this.update(cx, |dialog, cx| {
                    if matches!(dialog.phase, Phase::Running(_)) {
                        dialog.phase = Phase::Running(progress);
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
            let result = result_receiver.await.unwrap_or_else(|_| {
                Err(tr_anyhow!(
                    "설치가 중단되었습니다",
                    "The installation was interrupted"
                ))
            });
            this.update(cx, |dialog, cx| dialog.finish(result, &project_name, cx))
                .log_err();
        }));
        cx.notify();
    }

    fn finish(
        &mut self,
        result: Result<InstallOutcome>,
        project_name: &str,
        cx: &mut Context<Self>,
    ) {
        self.task = None;
        self.cancel = None;
        self.phase = Phase::Choosing;
        match result {
            Ok(InstallOutcome::Installed {
                file_count,
                total_bytes,
            }) => {
                let message = match self.kind {
                    InstallKind::AssetPack => trf!(
                        "{}을(를) {project_name}에 추가했습니다 (파일 {file_count}개, {})",
                        "Added {} to {project_name} ({file_count} files, {})",
                        self.item.title,
                        format_bytes(total_bytes)
                    ),
                    InstallKind::Plugin => trf!(
                        "{} 플러그인을 {project_name}에 설치했습니다 ({}). 프로젝트를 열면 적용됩니다.",
                        "Installed the {} plugin in {project_name} ({}). It loads when you open the project.",
                        self.item.title,
                        format_bytes(total_bytes)
                    ),
                };
                self.state
                    .update(cx, |state, cx| state.toast(message, ToastKind::Success, cx));
                cx.emit(DialogEvent::Close);
                return;
            }
            Ok(InstallOutcome::Conflicts(conflict)) => {
                self.phase = Phase::Conflicts(conflict);
            }
            Ok(InstallOutcome::Cancelled) => {}
            Err(error) => {
                log::warn!("Fab install failed: {error:#}");
                self.error = Some(if fab::is_session_expired(&error) {
                    tr!(
                        "Epic 로그인이 만료되었습니다. Fab 탭에서 다시 로그인하세요.",
                        "Your Epic sign-in has expired. Sign in again in the Fab tab."
                    )
                    .to_string()
                } else {
                    format!("{error:#}")
                });
            }
        }
        if self.close_when_stopped {
            cx.emit(DialogEvent::Close);
        }
        cx.notify();
    }

    fn render_projects(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.projects.is_empty() {
            return error_note(
                theme,
                tr!(
                    "추가할 프로젝트가 없습니다. 프로젝트 탭에서 먼저 프로젝트를 추가하세요.",
                    "There are no projects to add to. Add a project in the Projects tab first."
                ),
            )
            .into_any_element();
        }
        let busy = self.is_running();
        div()
            .id("fab-install-projects")
            .flex()
            .flex_none()
            .flex_col()
            .gap_0p5()
            .max_h(rems(10.0))
            .overflow_y_scroll()
            .children(self.projects.iter().enumerate().map(|(index, row)| {
                let key = row.key.clone();
                let version = project_version(row)
                    .map(|version| format!("{}.{}", version.major, version.minor))
                    .or_else(|| row.association.clone())
                    .unwrap_or_else(|| tr!("알 수 없음", "Unknown").to_string());
                Radio::new(
                    ("fab-install-project", index),
                    self.selected_project.as_deref() == Some(row.key.as_str()),
                )
                .disabled(busy)
                .on_click(cx.listener(move |this, _, _, cx| this.select_project(key.clone(), cx)))
                .child(
                    div()
                        .w(rems(11.0))
                        .flex_none()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .w(rems(3.5))
                        .flex_none()
                        .text_color(theme.text_muted)
                        .child(version),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.text_muted)
                        .child(row.folder.clone()),
                )
            }))
            .into_any_element()
    }

    fn render_versions(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.is_running();
        let engine = self.selected_row().and_then(project_version);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_0p5()
            .children(
                self.item
                    .project_versions
                    .iter()
                    .enumerate()
                    .map(|(index, version)| {
                        let label = version
                            .engine_range_label()
                            .map(|range| format!("UE {range}"))
                            .unwrap_or_else(|| version.artifact_id.clone());
                        Radio::new(
                            ("fab-install-version", index),
                            self.selected_version == Some(index),
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.select_version(index, cx)))
                        .child(div().font_weight(FontWeight::MEDIUM).child(label))
                        .when(supports(version, engine), |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.success)
                                    .child(tr!("이 프로젝트와 호환", "Matches this project")),
                            )
                        })
                    }),
            )
            .into_any_element()
    }

    fn render_progress(&self, theme: &Theme, progress: InstallProgress) -> AnyElement {
        let fraction = progress.fraction();
        let percent = fraction
            .map(|fraction| format!(" ({:.0}%)", fraction * 100.0))
            .unwrap_or_default();
        let message = match progress.stage {
            InstallStage::Preparing => {
                tr!("다운로드 준비 중…", "Preparing the download…").to_string()
            }
            InstallStage::Downloading => trf!(
                "내려받는 중… {} / {}{percent}",
                "Downloading… {} / {}{percent}",
                format_bytes(progress.done),
                format_bytes(progress.total)
            ),
            InstallStage::Verifying => trf!(
                "파일 확인 중… {} / {}",
                "Verifying files… {} / {}",
                progress.done,
                progress.total
            ),
            InstallStage::Moving => trf!(
                "프로젝트에 넣는 중… {} / {}",
                "Adding to the project… {} / {}",
                progress.done,
                progress.total
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(spinner_text(theme, message))
            .child(
                div()
                    .h(rems(0.4))
                    .w_full()
                    .rounded_full()
                    .bg(theme.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(theme.accent)
                            .w(relative(fraction.unwrap_or(0.0))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for FabInstallDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let engine = self.selected_row().and_then(project_version);
        let mismatch = self
            .selected_version
            .and_then(|index| self.item.project_versions.get(index))
            .filter(|version| engine.is_some() && !supports(version, engine))
            .and(engine);
        let project_running = self
            .selected_project
            .as_deref()
            .is_some_and(|key| self.state.read(cx).is_project_running(key));
        let blocked_by_editor = project_running && self.kind == InstallKind::Plugin;
        let can_start = self.can_start() && !blocked_by_editor;
        let (start_label, replace_label) = match self.kind {
            InstallKind::AssetPack => (
                tr!("추가", "Add"),
                tr!("덮어쓰고 추가", "Overwrite and Add"),
            ),
            InstallKind::Plugin => (
                tr!("설치", "Install"),
                tr!("교체하고 설치", "Replace and Install"),
            ),
        };
        let footer = match &self.phase {
            Phase::Running(_) | Phase::Cancelling => dialog_footer(&theme).child(
                Button::new(
                    "fab-install-stop",
                    if self.phase == Phase::Cancelling {
                        tr!("취소하는 중…", "Cancelling…")
                    } else {
                        tr!("취소", "Cancel")
                    },
                )
                .disabled(self.phase == Phase::Cancelling)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            ),
            Phase::Conflicts { .. } => dialog_footer(&theme)
                .child(
                    Button::new("fab-install-cancel", tr!("취소", "Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
                .child(
                    Button::new("fab-install-overwrite", replace_label)
                        .danger()
                        .disabled(!can_start)
                        .on_click(cx.listener(|this, _, _, cx| this.start(true, cx))),
                ),
            Phase::Choosing => dialog_footer(&theme)
                .child(
                    Button::new("fab-install-cancel", tr!("취소", "Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
                .child(
                    Button::new("fab-install-start", start_label)
                        .primary()
                        .disabled(!can_start)
                        .on_click(cx.listener(|this, _, _, cx| this.start(false, cx))),
                ),
        };
        let status: Option<AnyElement> = match &self.phase {
            Phase::Running(progress) => Some(self.render_progress(&theme, *progress)),
            Phase::Cancelling => {
                Some(spinner_text(&theme, tr!("취소하는 중…", "Cancelling…")).into_any_element())
            }
            Phase::Conflicts(Conflict::PluginFolder { folder }) => Some(
                warning_note(
                    &theme,
                    trf!(
                        "프로젝트에 이미 {folder} 폴더가 있습니다. 기존 폴더를 휴지통으로 옮기고 새로 설치합니다.",
                        "The project already has a {folder} folder. It moves to the Recycle Bin and the plugin is installed fresh."
                    ),
                )
                .into_any_element(),
            ),
            Phase::Conflicts(Conflict::Files { existing, sample }) => {
                let more = existing.saturating_sub(sample.len());
                let mut text = trf!(
                    "프로젝트에 이미 있는 파일 {existing}개를 덮어씁니다.",
                    "This overwrites {existing} files that already exist in the project."
                );
                for name in sample {
                    text.push_str("\n• ");
                    text.push_str(name);
                }
                if more > 0 {
                    text.push_str(&trf!("\n… 외 {more}개", "\n… and {more} more"));
                }
                Some(warning_note(&theme, text).into_any_element())
            }
            Phase::Choosing => None,
        };
        dialog_frame(
            &theme,
            tr!("프로젝트에 추가", "Add to Project"),
            38.0,
            cx.listener(|this, _, _, cx| this.close(cx)),
        )
        .child(
            dialog_body(&theme)
                .id("fab-install-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.item.title.clone()),
                        )
                        .child(div().text_color(theme.text_muted).child(match self.kind {
                            InstallKind::AssetPack => tr!(
                                "에셋 팩의 파일을 프로젝트의 Content 폴더에 추가합니다.",
                                "Adds the asset pack's files to the project's Content folder."
                            ),
                            InstallKind::Plugin => tr!(
                                "플러그인을 프로젝트의 Plugins 폴더에 설치합니다. 엔진 폴더는 건드리지 않습니다.",
                                "Installs the plugin in the project's Plugins folder. Engine folders are left untouched."
                            ),
                        })),
                )
                .child(section_label(&theme, tr!("프로젝트", "Project")))
                .child(self.render_projects(&theme, cx))
                .child(section_label(
                    &theme,
                    match self.kind {
                        InstallKind::AssetPack => tr!("에셋 버전", "Asset Version"),
                        InstallKind::Plugin => tr!("플러그인 버전", "Plugin Version"),
                    },
                ))
                .child(self.render_versions(&theme, cx))
                .when_some(mismatch, |this, engine| {
                    let text = match self.kind {
                        InstallKind::AssetPack => trf!(
                            "선택한 버전은 이 프로젝트의 엔진(UE {}.{})을 지원하지 않습니다. 에셋이 열리지 않을 수 있습니다.",
                            "The selected version does not support this project's engine (UE {}.{}). The assets may not open.",
                            engine.major,
                            engine.minor
                        ),
                        InstallKind::Plugin => trf!(
                            "선택한 버전은 이 프로젝트의 엔진(UE {}.{})용이 아닙니다. 플러그인은 빌드된 엔진 버전에서만 불러올 수 있습니다.",
                            "The selected version is not built for this project's engine (UE {}.{}). Plugins only load in the engine version they were built for.",
                            engine.major,
                            engine.minor
                        ),
                    };
                    this.child(warning_note(&theme, text))
                })
                .when(blocked_by_editor, |this| {
                    this.child(warning_note(
                        &theme,
                        tr!(
                            "이 프로젝트가 에디터에서 열려 있습니다. 에디터를 닫은 뒤 플러그인을 설치하세요.",
                            "This project is open in the editor. Close the editor, then install the plugin."
                        ),
                    ))
                })
                .when(project_running && !blocked_by_editor, |this| {
                    this.child(warning_note(
                        &theme,
                        tr!(
                            "이 프로젝트가 에디터에서 열려 있습니다. 덮어쓰는 파일은 에디터를 다시 열어야 반영될 수 있습니다.",
                            "This project is open in the editor. Overwritten files may need an editor restart to appear."
                        ),
                    ))
                })
                .children(status)
                .when_some(self.error.clone(), |this, error| {
                    this.child(error_note(&theme, error))
                }),
        )
        .child(footer)
    }
}
