use crate::fab::{self, FabLibraryItem, FabProjectVersion, FabSession};
use crate::fab_bridge::{ButtonStyle, PanelBlock, PanelButton, SelectOption, Tone};
use crate::fab_install::{
    Conflict, InstallKind, InstallOutcome, InstallProgress, InstallRequest, InstallStage, install,
};
use crate::projects::{ProjectPresence, ProjectRow};
use crate::state::{HubState, ToastKind};
use crate::unreal::EngineVersion;
use crate::util::{ResultExt, format_bytes};
use anyhow::Result;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{App, Context, Entity, EventEmitter, Task};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportStatusKind {
    Running,
    Succeeded,
    Failed,
}

const ACTION_PROJECT: &str = "project";
const ACTION_VERSION: &str = "version";
const ACTION_EXPORT: &str = "export";
const ACTION_OVERWRITE: &str = "overwrite";
const ACTION_DISMISS_CONFLICT: &str = "dismissConflict";
const ACTION_STOP: &str = "stop";

pub enum FabExportEvent {
    SessionExpired,
    Finished,
}

pub struct FabExportPanel {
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
    completed: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    task: Option<Task<()>>,
}

impl EventEmitter<FabExportEvent> for FabExportPanel {}

fn project_version(row: &ProjectRow) -> Option<EngineVersion> {
    row.version_sort_key
}

fn supports(version: &FabProjectVersion, engine: Option<EngineVersion>) -> bool {
    engine.is_some_and(|engine| version.supports(engine.major, engine.minor))
}

fn version_label(version: &FabProjectVersion) -> String {
    version
        .engine_range_label()
        .map(|range| format!("Unreal Engine {range}"))
        .unwrap_or_else(|| version.artifact_id.clone())
}

fn project_engine_label(row: &ProjectRow) -> String {
    project_version(row)
        .map(|version| format!("UE {}.{}", version.major, version.minor))
        .or_else(|| row.association.clone())
        .unwrap_or_else(|| tr!("알 수 없음", "Unknown").to_string())
}

impl FabExportPanel {
    pub fn new(
        state: Entity<HubState>,
        item: FabLibraryItem,
        session: FabSession,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = if item.is_plugin() {
            InstallKind::Plugin
        } else {
            InstallKind::AssetPack
        };
        let mut panel = Self {
            state,
            session,
            item,
            kind,
            projects: Vec::new(),
            selected_project: None,
            selected_version: None,
            version_picked: false,
            phase: Phase::Choosing,
            error: None,
            completed: None,
            cancel: None,
            task: None,
        };
        panel.refresh_projects(cx);
        panel
    }

    pub fn item(&self) -> &FabLibraryItem {
        &self.item
    }

    pub fn set_session(&mut self, session: FabSession) {
        self.session = session;
    }

    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running(_) | Phase::Cancelling)
    }

    pub fn status(&self) -> Option<(String, ExportStatusKind)> {
        match &self.phase {
            Phase::Running(progress) => {
                Some((progress_message(*progress), ExportStatusKind::Running))
            }
            Phase::Cancelling => Some((
                tr!("취소하는 중…", "Cancelling…").to_string(),
                ExportStatusKind::Running,
            )),
            Phase::Choosing | Phase::Conflicts(_) => {
                if let Some(error) = &self.error {
                    Some((error.clone(), ExportStatusKind::Failed))
                } else {
                    self.completed
                        .clone()
                        .map(|message| (message, ExportStatusKind::Succeeded))
                }
            }
        }
    }

    pub fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let mut projects: Vec<ProjectRow> = self
            .state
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
        self.projects = projects;
        let still_present = self
            .selected_project
            .as_deref()
            .is_some_and(|key| self.projects.iter().any(|row| row.key == key));
        if !still_present {
            self.selected_project = self
                .projects
                .iter()
                .find(|row| {
                    self.item
                        .project_versions
                        .iter()
                        .any(|version| supports(version, project_version(row)))
                })
                .or_else(|| self.projects.first())
                .map(|row| row.key.clone());
            if !self.version_picked {
                self.selected_version = self.suggested_version();
            }
        }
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

    fn reset_feedback(&mut self) {
        self.phase = Phase::Choosing;
        self.error = None;
        self.completed = None;
    }

    fn select_project(&mut self, key: String, cx: &mut Context<Self>) {
        self.selected_project = Some(key);
        if !self.version_picked {
            self.selected_version = self.suggested_version();
        }
        self.reset_feedback();
        cx.notify();
    }

    fn select_version(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_version = Some(index);
        self.version_picked = true;
        self.reset_feedback();
        cx.notify();
    }

    fn can_start(&self) -> bool {
        !self.is_running() && self.selected_row().is_some() && self.selected_version.is_some()
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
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
            .name("fab-export".into())
            .spawn(move || {
                let report = move |progress: InstallProgress| {
                    if progress_sender.unbounded_send(progress).is_err() {
                        log::debug!("Fab export progress receiver closed");
                    }
                };
                let result = install(&data_dir, request, &worker_cancel, &report);
                if result_sender.send(result).is_err() {
                    log::debug!("Fab export finished after the panel closed");
                }
            });
        if let Err(error) = spawned {
            self.error = Some(format!("{error}"));
            cx.notify();
            return;
        }
        self.cancel = Some(cancel);
        self.error = None;
        self.completed = None;
        self.phase = Phase::Running(InstallProgress::preparing());
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Some(progress) = progress_receiver.next().await {
                let updated = this.update(cx, |panel, cx| {
                    if matches!(panel.phase, Phase::Running(_)) {
                        panel.phase = Phase::Running(progress);
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
            let result = result_receiver.await.unwrap_or_else(|_| {
                Err(tr_anyhow!(
                    "익스포트가 중단되었습니다",
                    "The export was interrupted"
                ))
            });
            this.update(cx, |panel, cx| panel.finish(result, &project_name, cx))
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
                self.state.update(cx, |state, cx| {
                    state.toast(message.clone(), ToastKind::Success, cx)
                });
                self.completed = Some(message);
            }
            Ok(InstallOutcome::Conflicts(conflict)) => {
                self.phase = Phase::Conflicts(conflict);
            }
            Ok(InstallOutcome::Cancelled) => {}
            Err(error) => {
                log::warn!("Fab export failed: {error:#}");
                let expired = fab::is_session_expired(&error);
                self.error = Some(if expired {
                    tr!(
                        "Epic 로그인이 만료되었습니다. 계정을 다시 연결하세요.",
                        "Your Epic sign-in has expired. Connect your account again."
                    )
                    .to_string()
                } else {
                    format!("{error:#}")
                });
                if expired {
                    cx.emit(FabExportEvent::SessionExpired);
                }
            }
        }
        cx.emit(FabExportEvent::Finished);
        cx.notify();
    }

    pub fn perform(&mut self, action: &str, value: Option<&str>, cx: &mut Context<Self>) {
        match action {
            ACTION_PROJECT => {
                if let Some(key) =
                    value.filter(|key| self.projects.iter().any(|row| row.key == *key))
                {
                    self.select_project(key.to_string(), cx);
                }
            }
            ACTION_VERSION => {
                if let Some(index) = value
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|index| *index < self.item.project_versions.len())
                {
                    self.select_version(index, cx);
                }
            }
            ACTION_EXPORT => self.start(false, cx),
            ACTION_OVERWRITE => self.start(true, cx),
            ACTION_DISMISS_CONFLICT => {
                if matches!(self.phase, Phase::Conflicts(_)) {
                    self.reset_feedback();
                    cx.notify();
                }
            }
            ACTION_STOP => self.stop(cx),
            unknown => log::debug!("Ignoring unknown Fab export action {unknown}"),
        }
    }

    pub fn blocks(&self, cx: &App) -> Vec<PanelBlock> {
        let mut card = vec![PanelBlock::Heading {
            text: tr!("내 라이브러리에 저장됨", "Saved in My Library").to_string(),
            check: true,
        }];
        if !(self.item.is_asset_pack() || self.item.is_plugin()) {
            card.push(PanelBlock::note(
                Tone::Warning,
                tr!(
                    "이 에셋은 프로젝트로 바로 익스포트할 수 없는 형식입니다. 전체 페이지에서 내려받으세요.",
                    "This asset cannot be exported straight into a project. Download it from its full page."
                ),
            ));
            return vec![PanelBlock::Card { blocks: card }];
        }
        let engine = self.selected_row().and_then(project_version);
        let project_running = self
            .selected_project
            .as_deref()
            .is_some_and(|key| self.state.read(cx).is_project_running(key));
        let blocked_by_editor = project_running && self.kind == InstallKind::Plugin;
        let busy = self.is_running();
        if self.projects.is_empty() {
            card.push(PanelBlock::note(
                Tone::Error,
                tr!(
                    "익스포트할 프로젝트가 없습니다. 프로젝트 탭에서 먼저 프로젝트를 추가하세요.",
                    "There are no projects to export to. Add a project in the Projects tab first."
                ),
            ));
        } else {
            card.push(PanelBlock::Select {
                id: ACTION_PROJECT,
                label: tr!("익스포트 대상", "Export Target").to_string(),
                placeholder: tr!("익스포트 대상을 선택하세요", "Select an export target")
                    .to_string(),
                value: self.selected_project.clone(),
                options: self
                    .projects
                    .iter()
                    .map(|row| SelectOption {
                        value: row.key.clone(),
                        label: format!("{} ({})", row.name, project_engine_label(row)),
                    })
                    .collect(),
                disabled: busy,
            });
        }
        card.push(PanelBlock::Select {
            id: ACTION_VERSION,
            label: tr!("포맷", "Format").to_string(),
            placeholder: tr!("포맷을 선택하세요", "Select a format").to_string(),
            value: self.selected_version.map(|index| index.to_string()),
            options: self
                .item
                .project_versions
                .iter()
                .enumerate()
                .map(|(index, version)| SelectOption {
                    value: index.to_string(),
                    label: if supports(version, engine) {
                        trf!(
                            "{} · 이 프로젝트와 호환",
                            "{} · Matches this project",
                            version_label(version)
                        )
                    } else {
                        version_label(version)
                    },
                })
                .collect(),
            disabled: busy || self.item.project_versions.is_empty(),
        });
        card.push(PanelBlock::muted(match self.kind {
            InstallKind::AssetPack => tr!(
                "에셋 팩의 파일을 프로젝트의 Content 폴더에 추가합니다.",
                "Adds the asset pack's files to the project's Content folder."
            ),
            InstallKind::Plugin => tr!(
                "플러그인을 프로젝트의 Plugins 폴더에 설치합니다. 엔진 폴더는 건드리지 않습니다.",
                "Installs the plugin in the project's Plugins folder. Engine folders are left untouched."
            ),
        }));
        let mismatch = self
            .selected_version
            .and_then(|index| self.item.project_versions.get(index))
            .filter(|version| engine.is_some() && !supports(version, engine))
            .and(engine);
        if let Some(engine) = mismatch {
            card.push(PanelBlock::note(
                Tone::Warning,
                match self.kind {
                    InstallKind::AssetPack => trf!(
                        "선택한 포맷은 이 프로젝트의 엔진(UE {}.{})을 지원하지 않습니다. 에셋이 열리지 않을 수 있습니다.",
                        "The selected format does not support this project's engine (UE {}.{}). The assets may not open.",
                        engine.major,
                        engine.minor
                    ),
                    InstallKind::Plugin => trf!(
                        "선택한 포맷은 이 프로젝트의 엔진(UE {}.{})용이 아닙니다. 플러그인은 빌드된 엔진 버전에서만 불러올 수 있습니다.",
                        "The selected format is not built for this project's engine (UE {}.{}). Plugins only load in the engine version they were built for.",
                        engine.major,
                        engine.minor
                    ),
                },
            ));
        }
        if blocked_by_editor {
            card.push(PanelBlock::note(
                Tone::Warning,
                tr!(
                    "이 프로젝트가 에디터에서 열려 있습니다. 에디터를 닫은 뒤 플러그인을 설치하세요.",
                    "This project is open in the editor. Close the editor, then install the plugin."
                ),
            ));
        } else if project_running {
            card.push(PanelBlock::note(
                Tone::Warning,
                tr!(
                    "이 프로젝트가 에디터에서 열려 있습니다. 덮어쓰는 파일은 에디터를 다시 열어야 반영될 수 있습니다.",
                    "This project is open in the editor. Overwritten files may need an editor restart to appear."
                ),
            ));
        }
        card.extend(self.status_blocks());
        if let Some(message) = &self.completed {
            card.push(PanelBlock::note(Tone::Success, message.clone()));
        }
        if let Some(error) = &self.error {
            card.push(PanelBlock::note(Tone::Error, error.clone()));
        }
        card.push(PanelBlock::Buttons {
            buttons: self.buttons(self.can_start() && !blocked_by_editor),
        });
        vec![PanelBlock::Card { blocks: card }]
    }

    fn status_blocks(&self) -> Option<PanelBlock> {
        match &self.phase {
            Phase::Running(progress) => Some(PanelBlock::Progress {
                text: progress_message(*progress),
                fraction: progress.fraction(),
            }),
            Phase::Cancelling => Some(PanelBlock::spinner(tr!("취소하는 중…", "Cancelling…"))),
            Phase::Conflicts(Conflict::PluginFolder { folder }) => Some(PanelBlock::note(
                Tone::Warning,
                trf!(
                    "프로젝트에 이미 {folder} 폴더가 있습니다. 기존 폴더를 휴지통으로 옮기고 새로 설치합니다.",
                    "The project already has a {folder} folder. It moves to the Recycle Bin and the plugin is installed fresh."
                ),
            )),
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
                Some(PanelBlock::note(Tone::Warning, text))
            }
            Phase::Choosing => None,
        }
    }

    fn buttons(&self, can_start: bool) -> Vec<PanelButton> {
        let (start_label, replace_label) = match self.kind {
            InstallKind::AssetPack => (
                tr!("익스포트", "Export"),
                tr!("덮어쓰고 익스포트", "Overwrite and Export"),
            ),
            InstallKind::Plugin => (
                tr!("설치", "Install"),
                tr!("교체하고 설치", "Replace and Install"),
            ),
        };
        match &self.phase {
            Phase::Running(_) => vec![PanelButton::new(
                ACTION_STOP,
                tr!("취소", "Cancel"),
                ButtonStyle::Secondary,
            )],
            Phase::Cancelling => vec![
                PanelButton::new(
                    ACTION_STOP,
                    tr!("취소하는 중…", "Cancelling…"),
                    ButtonStyle::Secondary,
                )
                .disabled(true),
            ],
            Phase::Conflicts(_) => vec![
                PanelButton::new(
                    ACTION_DISMISS_CONFLICT,
                    tr!("취소", "Cancel"),
                    ButtonStyle::Secondary,
                ),
                PanelButton::new(ACTION_OVERWRITE, replace_label, ButtonStyle::Danger)
                    .disabled(!can_start),
            ],
            Phase::Choosing => vec![
                PanelButton::new(ACTION_EXPORT, start_label, ButtonStyle::Primary)
                    .disabled(!can_start),
            ],
        }
    }
}

fn progress_message(progress: InstallProgress) -> String {
    let percent = progress
        .fraction()
        .map(|fraction| format!(" ({:.0}%)", fraction * 100.0))
        .unwrap_or_default();
    match progress.stage {
        InstallStage::Preparing => tr!("다운로드 준비 중…", "Preparing the download…").to_string(),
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
    }
}
