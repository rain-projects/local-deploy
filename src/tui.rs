use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use tokio::sync::mpsc;
use zeroize::Zeroize;

use crate::credential;
use crate::engine::EventSink;
use crate::model::*;
use crate::ssh;
use crate::{DeployEngine, Store};

const FIELD_LABELS: [&str; 18] = [
    "项目名称",
    "项目绝对路径",
    "环境名称",
    "环境类型 development/staging/production",
    "SSH 主机",
    "SSH 端口",
    "SSH 用户名",
    "凭据 ID",
    "SSH 密码（编辑时留空表示不变）",
    "Maven 构建命令",
    "JAR 匹配规则",
    "远端正式文件绝对路径",
    "部署/重启命令",
    "HTTP 健康检查 URL（可留空）",
    "远程日志绝对路径（可留空）",
    "日志成功标记（可留空）",
    "Git 默认目标（如 local:dev，可留空）",
    "Git 合并分支（逗号分隔，可留空）",
];

pub async fn run(engine: DeployEngine) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let result = run_loop(&mut terminal, engine).await;
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: DeployEngine,
) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::load(engine, tx.clone())?;

    loop {
        while let Ok(message) = rx.try_recv() {
            app.handle_worker(message)?;
        }
        terminal.draw(|frame| app.render(frame))?;
        if app.quit {
            break;
        }
        if event::poll(Duration::from_millis(120))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.handle_key(key).await?;
        }
    }
    Ok(())
}

#[derive(Debug)]
enum Screen {
    Projects,
    Wizard,
    Preparing,
    GitSelect,
    RunConfirm(Box<PreparedRunPlan>),
    Running,
    History,
    RollbackConfirm(Box<PreparedRollbackPlan>),
    TrustConfirm {
        host_key: String,
        fingerprint: String,
    },
    DeleteConfirm,
    Message,
}

struct App {
    engine: DeployEngine,
    store: Store,
    tx: mpsc::UnboundedSender<WorkerMessage>,
    config: AppConfig,
    runs: Vec<RunRecord>,
    selected_project: usize,
    selected_run: usize,
    screen: Screen,
    wizard: Wizard,
    git_selector: Option<GitSelector>,
    pending_target: Option<(String, String, String)>,
    logs: Vec<String>,
    upload_progress: Option<(String, u64, u64)>,
    title: String,
    message: String,
    quit: bool,
}

impl App {
    fn load(engine: DeployEngine, tx: mpsc::UnboundedSender<WorkerMessage>) -> Result<Self> {
        let store = engine.store.clone();
        Ok(Self {
            config: store.load_config()?,
            runs: store.list_runs()?,
            engine,
            store,
            tx,
            selected_project: 0,
            selected_run: 0,
            screen: Screen::Projects,
            wizard: Wizard::new(),
            git_selector: None,
            pending_target: None,
            logs: Vec::new(),
            upload_progress: None,
            title: "local-deploy".into(),
            message: String::new(),
            quit: false,
        })
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        match &mut self.screen {
            Screen::Projects => self.handle_projects_key(key).await,
            Screen::Wizard => self.handle_wizard_key(key),
            Screen::GitSelect => self.handle_git_select_key(key),
            Screen::RunConfirm(plan) => {
                let plan = plan.as_ref().clone();
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => self.start_execute(plan),
                    KeyCode::Char('n') | KeyCode::Esc => {
                        if let Err(error) = self.engine.discard_run_plan(plan.id) {
                            self.show_message("取消计划清理失败", format!("{error:#}"));
                        } else {
                            self.screen = Screen::Projects;
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            Screen::RollbackConfirm(plan) => {
                let plan = plan.as_ref().clone();
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => self.start_rollback(plan),
                    KeyCode::Char('n') | KeyCode::Esc => self.screen = Screen::History,
                    _ => {}
                }
                Ok(())
            }
            Screen::TrustConfirm {
                host_key,
                fingerprint,
            } => {
                let host_key = host_key.clone();
                let fingerprint = fingerprint.clone();
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.store.trust_host(host_key, fingerprint.clone())?;
                        self.show_message("主机已信任", format!("已保存主机指纹：{fingerprint}"));
                    }
                    KeyCode::Char('n') | KeyCode::Esc => self.screen = Screen::Projects,
                    _ => {}
                }
                Ok(())
            }
            Screen::DeleteConfirm => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => self.delete_selected_project()?,
                    KeyCode::Char('n') | KeyCode::Esc => self.screen = Screen::Projects,
                    _ => {}
                }
                Ok(())
            }
            Screen::History => self.handle_history_key(key),
            Screen::Message => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                    self.screen = Screen::Projects;
                }
                Ok(())
            }
            Screen::Preparing | Screen::Running => {
                if key.code == KeyCode::Char('c') {
                    self.engine.cancel();
                    self.logs.push("已请求取消当前任务".into());
                }
                Ok(())
            }
        }
    }

    fn handle_git_select_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(selector) = &mut self.git_selector else {
            self.screen = Screen::Projects;
            return Ok(());
        };
        match key.code {
            KeyCode::Esc => {
                self.git_selector = None;
                self.pending_target = None;
                self.screen = Screen::Projects;
            }
            KeyCode::Up => selector.selected = selector.selected.saturating_sub(1),
            KeyCode::Down => {
                if selector.selected + 1 < selector.inspection.references.len() {
                    selector.selected += 1;
                }
            }
            KeyCode::Char('t') | KeyCode::Char('T') => selector.set_target(),
            KeyCode::Char(' ') => selector.toggle_merge(),
            KeyCode::Enter => {
                let overrides = selector.overrides()?;
                self.git_selector = None;
                self.start_prepare_with_git(Some(overrides))?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_projects_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Up => self.selected_project = self.selected_project.saturating_sub(1),
            KeyCode::Down => {
                if self.selected_project + 1 < self.config.projects.len() {
                    self.selected_project += 1;
                }
            }
            KeyCode::Char('n') => {
                self.wizard = Wizard::new();
                self.screen = Screen::Wizard;
            }
            KeyCode::Char('e') => {
                if let Some(project) = self.config.projects.get(self.selected_project).cloned() {
                    self.wizard = Wizard::from_project(project);
                    self.screen = Screen::Wizard;
                }
            }
            KeyCode::Char('d') if !self.config.projects.is_empty() => {
                self.screen = Screen::DeleteConfirm
            }
            KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter => self.start_git_inspect()?,
            KeyCode::Char('t') => self.start_host_inspect()?,
            KeyCode::Char('h') => {
                self.runs = self.store.list_runs()?;
                self.screen = Screen::History;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_wizard_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc => {
                self.wizard.clear_secret();
                self.screen = Screen::Projects;
            }
            KeyCode::Tab | KeyCode::Down => self.wizard.next(),
            KeyCode::BackTab | KeyCode::Up => self.wizard.previous(),
            KeyCode::Enter => {
                if self.wizard.active + 1 == self.wizard.values.len() {
                    self.save_wizard()?;
                } else {
                    self.wizard.next();
                }
            }
            KeyCode::Backspace => {
                self.wizard.values[self.wizard.active].pop();
            }
            KeyCode::Char(value) => self.wizard.values[self.wizard.active].push(value),
            _ => {}
        }
        Ok(())
    }

    fn handle_history_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Projects,
            KeyCode::Up => self.selected_run = self.selected_run.saturating_sub(1),
            KeyCode::Down => {
                if self.selected_run + 1 < self.runs.len() {
                    self.selected_run += 1;
                }
            }
            KeyCode::Char('b') => {
                if let Some(run) = self.runs.get(self.selected_run) {
                    match self.engine.prepare_rollback(run.id) {
                        Ok(plan) => self.screen = Screen::RollbackConfirm(Box::new(plan)),
                        Err(error) => self.show_message("无法回滚", error.to_string()),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn save_wizard(&mut self) -> Result<()> {
        let (project, mut password) = self.wizard.build()?;
        let credential_id = project.environments[0].credential_id.clone();
        let credential_result = if !password.is_empty() {
            credential::set_password(&credential_id, &password)
        } else {
            credential::exists(&credential_id).and_then(|exists| {
                if exists {
                    Ok(())
                } else {
                    Err(anyhow!("凭据不存在，请输入 SSH 密码"))
                }
            })
        };
        password.zeroize();
        self.wizard.clear_secret();
        credential_result?;

        if let Some(existing) = self
            .config
            .projects
            .iter_mut()
            .find(|item| item.id == project.id)
        {
            *existing = project;
        } else {
            self.config.projects.push(project);
            self.selected_project = self.config.projects.len() - 1;
        }
        self.config.revision += 1;
        self.store.save_config(&self.config)?;
        self.show_message(
            "项目已保存",
            "下一步按 t 检查并确认主机指纹，然后按 r 发布。".into(),
        );
        Ok(())
    }

    fn delete_selected_project(&mut self) -> Result<()> {
        if self.selected_project < self.config.projects.len() {
            self.config.projects.remove(self.selected_project);
            self.config.revision += 1;
            self.store.save_config(&self.config)?;
            self.selected_project = self
                .selected_project
                .min(self.config.projects.len().saturating_sub(1));
        }
        self.screen = Screen::Projects;
        Ok(())
    }

    fn selected_target(&self) -> Result<(String, String, String)> {
        let project = self
            .config
            .projects
            .get(self.selected_project)
            .ok_or_else(|| anyhow!("请先创建项目"))?;
        let pipeline = project
            .pipelines
            .first()
            .ok_or_else(|| anyhow!("项目没有流水线"))?;
        let environment = project
            .environments
            .iter()
            .find(|env| env.id == pipeline.environment_id)
            .ok_or_else(|| anyhow!("流水线环境不存在"))?;
        Ok((
            project.id.clone(),
            pipeline.id.clone(),
            environment.id.clone(),
        ))
    }

    fn start_git_inspect(&mut self) -> Result<()> {
        let (project, pipeline, environment) = self.selected_target()?;
        self.logs.clear();
        self.upload_progress = None;
        self.screen = Screen::Preparing;
        self.pending_target = Some((project.clone(), pipeline.clone(), environment));
        self.engine = DeployEngine::new(self.store.clone());
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let sink: Arc<dyn EventSink> = Arc::new(TuiEventSink(tx.clone()));
        tokio::spawn(async move {
            let result = engine
                .inspect_git(&project, &pipeline, true, sink)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerMessage::GitInspected(Box::new(result)));
        });
        Ok(())
    }

    fn start_prepare_with_git(&mut self, overrides: Option<GitRunOverrides>) -> Result<()> {
        let (project, pipeline, environment) = self
            .pending_target
            .take()
            .ok_or_else(|| anyhow!("缺少待发布目标"))?;
        self.logs.clear();
        self.upload_progress = None;
        self.screen = Screen::Preparing;
        self.engine = DeployEngine::new(self.store.clone());
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let sink: Arc<dyn EventSink> = Arc::new(TuiEventSink(tx.clone()));
        tokio::spawn(async move {
            let result = engine
                .prepare_run_with_git(&project, &pipeline, &environment, overrides, sink)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerMessage::Prepared(Box::new(result)));
        });
        Ok(())
    }

    fn start_execute(&mut self, plan: PreparedRunPlan) {
        self.screen = Screen::Running;
        self.upload_progress = None;
        self.engine = DeployEngine::new(self.store.clone());
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let sink: Arc<dyn EventSink> = Arc::new(TuiEventSink(tx.clone()));
        tokio::spawn(async move {
            let result = engine
                .execute_run(plan.id, &plan.approval_code, sink)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerMessage::Executed(Box::new(result)));
        });
    }

    fn start_host_inspect(&mut self) -> Result<()> {
        let project = self
            .config
            .projects
            .get(self.selected_project)
            .ok_or_else(|| anyhow!("请先创建项目"))?;
        let environment = project
            .environments
            .first()
            .ok_or_else(|| anyhow!("项目没有环境"))?
            .clone();
        self.logs = vec![format!(
            "正在检查 {}:{} 的 SSH 主机指纹…",
            environment.host, environment.port
        )];
        self.screen = Screen::Preparing;
        let host_key = ssh::host_key(&environment.host, environment.port);
        let expected = self.store.load_known_hosts()?.get(&host_key).cloned();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match ssh::inspect_host(&environment.host, environment.port, 10).await {
                Ok(fingerprint) => match expected {
                    Some(saved) if saved != fingerprint => Err(format!(
                        "SSH 主机指纹发生变化：已保存 {saved}，当前 {fingerprint}"
                    )),
                    Some(_) => Ok((host_key, fingerprint, true)),
                    None => Ok((host_key, fingerprint, false)),
                },
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = tx.send(WorkerMessage::HostInspected(result));
        });
        Ok(())
    }

    fn start_rollback(&mut self, plan: PreparedRollbackPlan) {
        self.logs.clear();
        self.upload_progress = None;
        self.screen = Screen::Running;
        self.engine = DeployEngine::new(self.store.clone());
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let sink: Arc<dyn EventSink> = Arc::new(TuiEventSink(tx.clone()));
        tokio::spawn(async move {
            let result = engine
                .execute_rollback(plan.id, &plan.approval_code, sink)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerMessage::RolledBack(Box::new(result)));
        });
    }

    fn handle_worker(&mut self, message: WorkerMessage) -> Result<()> {
        match message {
            WorkerMessage::Event(event) => self.push_event(event),
            WorkerMessage::GitInspected(result) => match *result {
                Ok(inspection) => {
                    if inspection.detected {
                        self.git_selector = Some(GitSelector::new(inspection)?);
                        self.screen = Screen::GitSelect;
                    } else {
                        self.start_prepare_with_git(None)?;
                    }
                }
                Err(error) => {
                    self.pending_target = None;
                    self.show_message("Git 检查失败", error);
                }
            },
            WorkerMessage::Prepared(result) => match *result {
                Ok(plan) => self.screen = Screen::RunConfirm(Box::new(plan)),
                Err(error) => self.show_message("准备失败", error),
            },
            WorkerMessage::Executed(result) => match *result {
                Ok(run) => {
                    self.runs = self.store.list_runs()?;
                    if run.status == RunStatus::Success {
                        self.show_message("执行完成", format!("运行 {} 状态：Success", run.id));
                    } else {
                        self.show_message(
                            "执行失败",
                            format!(
                                "运行 {} 状态：{:?}\n{}",
                                run.id,
                                run.status,
                                run.error.as_deref().unwrap_or("未提供错误信息")
                            ),
                        );
                    }
                }
                Err(error) => self.show_message("执行失败", error),
            },
            WorkerMessage::HostInspected(Ok((host_key, fingerprint, trusted))) => {
                if trusted {
                    self.show_message("主机指纹已验证", format!("{host_key}\n{fingerprint}"));
                } else {
                    self.screen = Screen::TrustConfirm {
                        host_key,
                        fingerprint,
                    }
                }
            }
            WorkerMessage::HostInspected(Err(error)) => self.show_message("指纹检查失败", error),
            WorkerMessage::RolledBack(result) => match *result {
                Ok(run) => {
                    self.runs = self.store.list_runs()?;
                    self.show_message("回滚完成", format!("运行 {} 已回滚并完成验证", run.id));
                }
                Err(error) => self.show_message("回滚失败", error),
            },
        }
        Ok(())
    }

    fn push_event(&mut self, event: RunEvent) {
        if let RunEvent::UploadProgress {
            step_id,
            sent_bytes,
            total_bytes,
        } = &event
        {
            self.upload_progress = Some((step_id.clone(), *sent_bytes, *total_bytes));
            return;
        }
        let line = match event {
            RunEvent::RunStarted { run_id, .. } => {
                self.upload_progress = None;
                format!("运行开始：{run_id}")
            }
            RunEvent::StepStarted { step_id, name } => {
                if self
                    .upload_progress
                    .as_ref()
                    .is_some_and(|(upload_step, _, _)| upload_step != &step_id)
                {
                    self.upload_progress = None;
                }
                format!("> {name}")
            }
            RunEvent::Log {
                stream, message, ..
            } => format!("[{stream:?}] {message}"),
            RunEvent::StepFinished {
                status, message, ..
            } => format!("步骤结束：{status:?} {}", message.unwrap_or_default()),
            RunEvent::RunFinished { status, error, .. } => {
                self.upload_progress = None;
                format!("运行结束：{status:?} {}", error.unwrap_or_default())
            }
            RunEvent::UploadProgress { .. } => unreachable!(),
        };
        self.logs.push(line);
        if self.logs.len() > 5_000 {
            self.logs.drain(..1_000);
        }
    }

    fn show_message(&mut self, title: impl Into<String>, message: String) {
        self.title = title.into();
        self.message = message;
        self.screen = Screen::Message;
    }

    fn render(&mut self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        let sections = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(5),
                Constraint::Length(2),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    " local-deploy ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  本地一键构建与 SSH 发布"),
            ]))
            .block(Block::default().borders(Borders::ALL)),
            sections[0],
        );
        match &self.screen {
            Screen::Projects => self.render_projects(frame, sections[1]),
            Screen::Wizard => self.render_wizard(frame, sections[1]),
            Screen::GitSelect => self.render_git_select(frame, sections[1]),
            Screen::Preparing | Screen::Running => self.render_logs(frame, sections[1]),
            Screen::History => self.render_history(frame, sections[1]),
            Screen::RunConfirm(plan) => self.render_run_confirm(frame, sections[1], plan),
            Screen::RollbackConfirm(plan) => self.render_rollback_confirm(frame, sections[1], plan),
            Screen::TrustConfirm { host_key, fingerprint } => self.render_dialog(frame, sections[1], "确认 SSH 主机指纹", &format!("主机：{host_key}\n指纹：{fingerprint}\n\n请通过可信渠道核对。按 y 信任，n 取消。")),
            Screen::DeleteConfirm => self.render_dialog(frame, sections[1], "删除项目", "确认删除当前项目配置？按 y 删除，n 取消。凭据不会自动删除。"),
            Screen::Message => self.render_dialog(frame, sections[1], &self.title, &format!("{}\n\n按 Enter 返回。", self.message)),
        }
        let help = match self.screen {
            Screen::Projects => "n 新建  e 编辑  d 删除  t 信任主机  r 运行  h 历史  q 退出",
            Screen::Wizard => "Tab/↑↓ 切换字段  Enter 下一项/保存  Esc 取消",
            Screen::GitSelect => {
                "↑↓ 选择  t 设为目标  Space 按序选择合并分支  Enter 继续  Esc 取消"
            }
            Screen::History => "↑↓ 选择  b 生成回滚计划  Esc 返回",
            Screen::Preparing | Screen::Running => "c 请求取消",
            _ => "y 确认  n/Esc 取消",
        };
        frame.render_widget(
            Paragraph::new(help).alignment(Alignment::Center),
            sections[2],
        );
    }

    fn render_projects(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);
        let items: Vec<ListItem> = self
            .config
            .projects
            .iter()
            .map(|project| ListItem::new(format!("{}  [{}]", project.name, project.id)))
            .collect();
        let mut state = ListState::default()
            .with_selected((!items.is_empty()).then_some(self.selected_project));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(
                    Style::default()
                        .bg(Color::DarkGray)
                        .add_modifier(Modifier::BOLD),
                )
                .block(Block::default().title("项目").borders(Borders::ALL)),
            columns[0],
            &mut state,
        );
        let detail = self
            .config
            .projects
            .get(self.selected_project)
            .map(|project| {
                let env = project.environments.first();
                let pipeline = project.pipelines.first();
                format!(
                    "项目路径：{}\n环境：{}\n服务器：{}\n流水线：{}\n步骤数：{}\n配置修订：{}",
                    project.root.display(),
                    env.map(|e| e.name.as_str()).unwrap_or("-"),
                    env.map(|e| format!("{}@{}:{}", e.username, e.host, e.port))
                        .unwrap_or_else(|| "-".into()),
                    pipeline.map(|p| p.name.as_str()).unwrap_or("-"),
                    pipeline.map(|p| p.steps.len()).unwrap_or(0),
                    self.config.revision,
                )
            })
            .unwrap_or_else(|| "暂无项目。按 n 打开 Maven 部署向导。".into());
        frame.render_widget(
            Paragraph::new(detail)
                .wrap(Wrap { trim: false })
                .block(Block::default().title("详情").borders(Borders::ALL)),
            columns[1],
        );
    }

    fn render_wizard(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let rows: Vec<ListItem> = self
            .wizard
            .values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let shown = if index == 8 && !value.is_empty() {
                    "*".repeat(value.chars().count())
                } else {
                    value.clone()
                };
                ListItem::new(format!("{}\n  {}", FIELD_LABELS[index], shown))
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(self.wizard.active));
        frame.render_stateful_widget(
            List::new(rows)
                .highlight_style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
                .block(
                    Block::default()
                        .title("Maven 一键部署向导")
                        .borders(Borders::ALL),
                ),
            area,
            &mut state,
        );
    }

    fn render_logs(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let sections = if self.upload_progress.is_some() {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(3)])
                .split(area)
        } else {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(0), Constraint::Min(3)])
                .split(area)
        };
        if let Some((step_id, sent, total)) = &self.upload_progress {
            let ratio = if *total == 0 {
                1.0
            } else {
                (*sent as f64 / *total as f64).clamp(0.0, 1.0)
            };
            frame.render_widget(
                Gauge::default()
                    .block(Block::default().title("上传进度").borders(Borders::ALL))
                    .gauge_style(Style::default().fg(Color::Cyan))
                    .ratio(ratio)
                    .label(format!(
                        "{step_id}  {sent}/{total} 字节  {:.0}%",
                        ratio * 100.0
                    )),
                sections[0],
            );
        }
        let log_area = sections[1];
        let height = log_area.height.saturating_sub(2) as usize;
        let start = self.logs.len().saturating_sub(height);
        frame.render_widget(
            Paragraph::new(self.logs[start..].join("\n"))
                .wrap(Wrap { trim: false })
                .block(Block::default().title("执行日志").borders(Borders::ALL)),
            log_area,
        );
    }

    fn render_git_select(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(selector) = &self.git_selector else {
            return;
        };
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        let rows = selector
            .inspection
            .references
            .iter()
            .map(|reference| {
                let marker = if reference.reference == selector.target {
                    "[目标]"
                } else if let Some(index) = selector
                    .merges
                    .iter()
                    .position(|value| value == &reference.reference)
                {
                    return ListItem::new(format!(
                        "[合并 {}] {}\n  {}",
                        index + 1,
                        reference.reference,
                        reference.commit
                    ));
                } else {
                    "[    ]"
                };
                ListItem::new(format!(
                    "{marker} {}\n  {}",
                    reference.reference, reference.commit
                ))
            })
            .collect::<Vec<_>>();
        let mut state = ListState::default().with_selected(Some(selector.selected));
        frame.render_stateful_widget(
            List::new(rows)
                .highlight_style(Style::default().bg(Color::DarkGray))
                .block(Block::default().title("Git 分支").borders(Borders::ALL)),
            columns[0],
            &mut state,
        );
        let dirty = if selector.inspection.dirty_files.is_empty() {
            "主工作区干净".to_string()
        } else {
            format!(
                "警告：主工作区有 {} 个未提交条目，它们不会进入本次发布：\n{}",
                selector.inspection.dirty_files.len(),
                selector
                    .inspection
                    .dirty_files
                    .iter()
                    .take(20)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        frame.render_widget(
            Paragraph::new(format!(
                "仓库：{}\n目标：{}\n有序合并：{}\n\n{}",
                selector
                    .inspection
                    .repository_root
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".into()),
                selector.target,
                selector
                    .merges
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" -> "),
                dirty
            ))
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .title("Git 发布快照选择")
                    .borders(Borders::ALL),
            ),
            columns[1],
        );
    }

    fn render_history(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        let items: Vec<ListItem> = self
            .runs
            .iter()
            .map(|run| {
                ListItem::new(format!(
                    "{}  {:?}\n{} / {}",
                    run.started_at.format("%Y-%m-%d %H:%M:%S"),
                    run.status,
                    run.project_name,
                    run.pipeline_name
                ))
            })
            .collect();
        let mut state =
            ListState::default().with_selected((!items.is_empty()).then_some(self.selected_run));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(Style::default().bg(Color::DarkGray))
                .block(Block::default().title("历史").borders(Borders::ALL)),
            columns[0],
            &mut state,
        );
        let detail = self
            .runs
            .get(self.selected_run)
            .map(|run| {
                format!(
                    "运行 ID：{}\n环境：{}@{}:{}\n状态：{:?}\n产物：{}\n备份：{}\n错误：{}",
                    run.id,
                    run.environment.username,
                    run.environment.host,
                    run.environment.port,
                    run.status,
                    run.artifacts.len(),
                    run.uploads.iter().filter(|u| u.backup.is_some()).count(),
                    run.error.as_deref().unwrap_or("-")
                )
            })
            .unwrap_or_else(|| "暂无历史".into());
        frame.render_widget(
            Paragraph::new(detail)
                .wrap(Wrap { trim: false })
                .block(Block::default().title("运行详情").borders(Borders::ALL)),
            columns[1],
        );
    }

    fn render_run_confirm(
        &self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        plan: &PreparedRunPlan,
    ) {
        let artifacts = plan
            .artifacts
            .values()
            .map(|a| format!("{}\n  {}\n  SHA-256 {}", a.id, a.path.display(), a.sha256))
            .collect::<Vec<_>>()
            .join("\n");
        let remote_steps = describe_planned_steps(plan).join("\n");
        let git_snapshot = plan
            .git_snapshot
            .as_ref()
            .map(|snapshot| {
                format!(
                    "Git 仓库：{}\n目标：{} @ {}\n合并：{}\n最终 HEAD：{}\n源码树：{}\n主工作区未提交条目：{}（不会发布）\n",
                    snapshot.repository_root.display(),
                    snapshot.target.reference,
                    snapshot.target.commit,
                    snapshot
                        .merges
                        .iter()
                        .map(|value| format!("{} @ {}", value.reference, value.commit))
                        .collect::<Vec<_>>()
                        .join(" -> "),
                    snapshot.final_head,
                    snapshot.final_tree,
                    snapshot.dirty_files.len(),
                )
            })
            .unwrap_or_default();
        let production = plan.environment.kind == EnvironmentKind::Production;
        let risk = if production {
            "\n!!! 生产环境：请再次核对目标、路径与命令 !!!\n"
        } else {
            ""
        };
        let text = format!(
            "计划 ID：{}\n确认码：{}\n有效期：{}\n目标：{}@{}:{} ({})\n{}\n{}\n产物：\n{}\n\n待执行步骤：\n{}\n\n按 y 确认远程写入，n 取消。",
            plan.id,
            plan.approval_code,
            plan.expires_at,
            plan.environment.username,
            plan.environment.host,
            plan.environment.port,
            plan.environment.name,
            risk,
            git_snapshot,
            artifacts,
            remote_steps
        );
        self.render_dialog_colored(
            frame,
            area,
            if production {
                "生产环境发布计划确认"
            } else {
                "发布计划确认"
            },
            &text,
            if production { Color::Red } else { Color::Cyan },
        );
    }

    fn render_rollback_confirm(
        &self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        plan: &PreparedRollbackPlan,
    ) {
        let targets = plan
            .targets
            .iter()
            .map(|t| format!("{} <- {}", t.remote_final, t.backup))
            .collect::<Vec<_>>()
            .join("\n");
        let production = plan.environment.kind == EnvironmentKind::Production;
        self.render_dialog_colored(
            frame,
            area,
            if production {
                "生产环境回滚计划确认"
            } else {
                "回滚计划确认"
            },
            &format!(
                "计划 ID：{}\n确认码：{}\n源运行：{}\n目标主机：{}@{}:{}\n目标：\n{}\n\n回滚步骤：\n{}\n\n按 y 确认回滚，n 取消。",
                plan.id,
                plan.approval_code,
                plan.source_run_id,
                plan.environment.username,
                plan.environment.host,
                plan.environment.port,
                targets,
                plan.rollback_steps
                    .iter()
                    .map(describe_step_raw)
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            if production { Color::Red } else { Color::Cyan },
        );
    }

    fn render_dialog(&self, frame: &mut ratatui::Frame<'_>, area: Rect, title: &str, text: &str) {
        self.render_dialog_colored(frame, area, title, text, Color::Cyan);
    }

    fn render_dialog_colored(
        &self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        title: &str,
        text: &str,
        color: Color,
    ) {
        let popup = centered_rect(80, 80, area);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(text.to_string())
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .title(title)
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(color)),
                ),
            popup,
        );
    }
}

fn describe_planned_steps(plan: &PreparedRunPlan) -> Vec<String> {
    let mut uploads = BTreeMap::new();
    let mut descriptions = Vec::new();
    for step in plan.pipeline.steps.iter().skip(plan.prepared_steps) {
        let description = match step {
            Step::Upload {
                id,
                artifact_id,
                remote_path,
                mode,
                ..
            } => {
                let remote_final = render_plan_value(plan, remote_path, &uploads);
                let remote_temp = format!("{remote_final}.uploading-{}", plan.id);
                let backup = (*mode == UploadMode::AtomicReplace)
                    .then(|| format!("{remote_final}.bak-{}", plan.id));
                if let Some(artifact) = plan.artifacts.get(artifact_id) {
                    uploads.insert(
                        id.clone(),
                        UploadRecord {
                            step_id: id.clone(),
                            artifact_id: artifact_id.clone(),
                            remote_temp: remote_temp.clone(),
                            remote_final: remote_final.clone(),
                            backup: backup.clone(),
                            sha256: artifact.sha256.clone(),
                        },
                    );
                }
                format!(
                    "- {} ({id})\n  上传：{} -> {}\n  临时：{}\n  模式：{:?}{}",
                    step.name(),
                    artifact_id,
                    remote_final,
                    remote_temp,
                    mode,
                    backup
                        .as_ref()
                        .map(|path| format!("\n  备份（目标已存在时）：{path}"))
                        .unwrap_or_default()
                )
            }
            Step::RemoteCommand { command, .. } => format!(
                "- {} ({})\n  命令：{}",
                step.name(),
                step.id(),
                render_plan_value(plan, command, &uploads)
            ),
            Step::RemoteLogCheck {
                path,
                success_marker,
                attempts,
                timeout_secs,
                interval_secs,
                ..
            } => format!(
                "- {} ({})\n  日志：{}\n  成功标记：{:?}；{} 次，每次 {} 秒，间隔 {} 秒，仅检查本次新增日志",
                step.name(),
                step.id(),
                render_plan_value(plan, path, &uploads),
                success_marker,
                attempts,
                timeout_secs,
                interval_secs
            ),
            Step::HttpCheck {
                url,
                expected_status,
                body_contains,
                attempts,
                timeout_secs,
                interval_secs,
                ..
            } => format!(
                "- {} ({})\n  HTTP：{}\n  期望：{}{}；{} 次，每次 {} 秒，间隔 {} 秒",
                step.name(),
                step.id(),
                render_plan_value(plan, url, &uploads),
                expected_status,
                body_contains
                    .as_ref()
                    .map(|value| format!(" 且正文包含 {value:?}"))
                    .unwrap_or_default(),
                attempts,
                timeout_secs,
                interval_secs
            ),
            _ => describe_step_raw(step),
        };
        descriptions.push(description);
    }
    descriptions
}

fn render_plan_value(
    plan: &PreparedRunPlan,
    source: &str,
    uploads: &BTreeMap<String, UploadRecord>,
) -> String {
    crate::template::render(
        source,
        &plan
            .local_root
            .as_ref()
            .unwrap_or(&plan.project.root)
            .to_string_lossy(),
        &plan.id.to_string(),
        &plan.environment.name,
        &plan.artifacts,
        uploads,
    )
    .unwrap_or_else(|_| format!("{source} [模板尚无法展开]"))
}

fn describe_step_raw(step: &Step) -> String {
    match step {
        Step::LocalCommand { command, .. } => {
            format!("- {} ({})\n  本地命令：{command}", step.name(), step.id())
        }
        Step::Artifact { pattern, .. } => {
            format!("- {} ({})\n  产物规则：{pattern}", step.name(), step.id())
        }
        Step::Upload { remote_path, .. } => {
            format!(
                "- {} ({})\n  上传目标：{remote_path}",
                step.name(),
                step.id()
            )
        }
        Step::RemoteCommand { command, .. } => {
            format!("- {} ({})\n  命令：{command}", step.name(), step.id())
        }
        Step::RemoteLogCheck {
            path,
            success_marker,
            ..
        } => format!(
            "- {} ({})\n  日志：{path}，成功标记 {success_marker:?}",
            step.name(),
            step.id()
        ),
        Step::HttpCheck {
            url,
            expected_status,
            body_contains,
            ..
        } => format!(
            "- {} ({})\n  HTTP：{url}，期望 {}{}",
            step.name(),
            step.id(),
            expected_status,
            body_contains
                .as_ref()
                .map(|value| format!(" 且正文包含 {value:?}"))
                .unwrap_or_default()
        ),
    }
}

#[derive(Debug)]
enum WorkerMessage {
    Event(RunEvent),
    GitInspected(Box<std::result::Result<GitInspection, String>>),
    Prepared(Box<std::result::Result<PreparedRunPlan, String>>),
    Executed(Box<std::result::Result<RunRecord, String>>),
    HostInspected(std::result::Result<(String, String, bool), String>),
    RolledBack(Box<std::result::Result<RunRecord, String>>),
}

struct GitSelector {
    inspection: GitInspection,
    selected: usize,
    target: GitRefSpec,
    merges: Vec<GitRefSpec>,
}

impl GitSelector {
    fn new(inspection: GitInspection) -> Result<Self> {
        anyhow::ensure!(
            !inspection.references.is_empty(),
            "Git 仓库没有可发布的本地或 origin 分支"
        );
        let configured = inspection.defaults.clone();
        let target = configured
            .as_ref()
            .map(|value| value.target.clone())
            .filter(|value| {
                inspection
                    .references
                    .iter()
                    .any(|candidate| &candidate.reference == value)
            })
            .or_else(|| inspection.current_branch.clone())
            .filter(|value| {
                inspection
                    .references
                    .iter()
                    .any(|candidate| &candidate.reference == value)
            })
            .unwrap_or_else(|| inspection.references[0].reference.clone());
        let merges = configured
            .map(|value| value.merge_branches)
            .unwrap_or_default()
            .into_iter()
            .filter(|value| {
                value != &target
                    && inspection
                        .references
                        .iter()
                        .any(|candidate| &candidate.reference == value)
            })
            .collect();
        let selected = inspection
            .references
            .iter()
            .position(|value| value.reference == target)
            .unwrap_or(0);
        Ok(Self {
            inspection,
            selected,
            target,
            merges,
        })
    }

    fn selected_ref(&self) -> Option<GitRefSpec> {
        self.inspection
            .references
            .get(self.selected)
            .map(|value| value.reference.clone())
    }

    fn set_target(&mut self) {
        if let Some(reference) = self.selected_ref() {
            self.merges.retain(|value| value != &reference);
            self.target = reference;
        }
    }

    fn toggle_merge(&mut self) {
        let Some(reference) = self.selected_ref() else {
            return;
        };
        if reference == self.target {
            return;
        }
        if let Some(index) = self.merges.iter().position(|value| value == &reference) {
            self.merges.remove(index);
        } else {
            self.merges.push(reference);
        }
    }

    fn overrides(&self) -> Result<GitRunOverrides> {
        anyhow::ensure!(
            self.inspection
                .references
                .iter()
                .any(|value| value.reference == self.target),
            "Git 目标分支已不存在"
        );
        Ok(GitRunOverrides {
            target: Some(self.target.clone()),
            merge_branches: Some(self.merges.clone()),
        })
    }
}

struct TuiEventSink(mpsc::UnboundedSender<WorkerMessage>);

impl EventSink for TuiEventSink {
    fn emit(&self, event: RunEvent) {
        let _ = self.0.send(WorkerMessage::Event(event));
    }
}

struct Wizard {
    values: Vec<String>,
    active: usize,
    existing: Option<Project>,
}

impl Wizard {
    fn new() -> Self {
        Self {
            values: vec![
                String::new(),
                String::new(),
                "test".into(),
                "staging".into(),
                String::new(),
                "22".into(),
                "root".into(),
                "default-server".into(),
                String::new(),
                "mvnw.cmd clean package -DskipTests".into(),
                "target/*.jar".into(),
                "/opt/app/app.jar".into(),
                "systemctl restart app".into(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ],
            active: 0,
            existing: None,
        }
    }

    fn from_project(project: Project) -> Self {
        let mut wizard = Self::new();
        let env = project.environments.first();
        let pipeline = project.pipelines.first();
        wizard.values[0] = project.name.clone();
        wizard.values[1] = project.root.to_string_lossy().to_string();
        if let Some(env) = env {
            wizard.values[2] = env.name.clone();
            wizard.values[3] = format!("{:?}", env.kind).to_lowercase();
            wizard.values[4] = env.host.clone();
            wizard.values[5] = env.port.to_string();
            wizard.values[6] = env.username.clone();
            wizard.values[7] = env.credential_id.clone();
        }
        if let Some(pipeline) = pipeline {
            for step in &pipeline.steps {
                match step {
                    Step::LocalCommand { command, .. } => wizard.values[9] = command.clone(),
                    Step::Artifact { pattern, .. } => wizard.values[10] = pattern.clone(),
                    Step::Upload { remote_path, .. } => wizard.values[11] = remote_path.clone(),
                    Step::RemoteCommand { command, .. } => wizard.values[12] = command.clone(),
                    Step::HttpCheck { url, .. } => wizard.values[13] = url.clone(),
                    Step::RemoteLogCheck {
                        path,
                        success_marker,
                        ..
                    } => {
                        wizard.values[14] = path.clone();
                        wizard.values[15] = success_marker.clone();
                    }
                }
            }
            if let Some(git) = &pipeline.git {
                wizard.values[16] = git.target.to_string();
                wizard.values[17] = git
                    .merge_branches
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
            }
        }
        wizard.existing = Some(project);
        wizard
    }

    fn next(&mut self) {
        self.active = (self.active + 1).min(self.values.len() - 1);
    }
    fn previous(&mut self) {
        self.active = self.active.saturating_sub(1);
    }

    fn clear_secret(&mut self) {
        if let Some(password) = self.values.get_mut(8) {
            password.zeroize();
            password.clear();
        }
    }

    fn build(&self) -> Result<(Project, String)> {
        for index in [0_usize, 1, 2, 4, 5, 6, 7, 9, 10, 11] {
            anyhow::ensure!(
                !self.values[index].trim().is_empty(),
                "{} 不能为空",
                FIELD_LABELS[index]
            );
        }
        let root = std::path::PathBuf::from(self.values[1].trim());
        anyhow::ensure!(root.is_absolute(), "项目路径必须是绝对路径");
        let port: u16 = self.values[5].trim().parse().context("SSH 端口无效")?;
        let kind = match self.values[3].trim().to_lowercase().as_str() {
            "development" | "dev" => EnvironmentKind::Development,
            "production" | "prod" => EnvironmentKind::Production,
            _ => EnvironmentKind::Staging,
        };
        let log_check_configured = self.values[14..=15]
            .iter()
            .any(|value| !value.trim().is_empty());
        if log_check_configured {
            anyhow::ensure!(
                !self.values[12].trim().is_empty()
                    && !self.values[14].trim().is_empty()
                    && !self.values[15].trim().is_empty(),
                "部署命令、远程日志路径和日志成功标记必须同时填写"
            );
        }
        let git = if self.values[16].trim().is_empty() {
            anyhow::ensure!(
                self.values[17].trim().is_empty(),
                "填写 Git 合并分支前必须填写 Git 默认目标"
            );
            None
        } else {
            let target = self.values[16]
                .trim()
                .parse::<GitRefSpec>()
                .map_err(|error| anyhow!(error))?;
            let merge_branches = self.values[17]
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.parse::<GitRefSpec>().map_err(|error| anyhow!(error)))
                .collect::<Result<Vec<_>>>()?;
            Some(GitPolicy {
                target,
                merge_branches,
            })
        };
        let project_id = self
            .existing
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| new_id("project"));
        let env_id = self
            .existing
            .as_ref()
            .and_then(|p| p.environments.first())
            .map(|e| e.id.clone())
            .unwrap_or_else(|| new_id("env"));
        let pipeline_id = self
            .existing
            .as_ref()
            .and_then(|p| p.pipelines.first())
            .map(|p| p.id.clone())
            .unwrap_or_else(|| new_id("pipeline"));
        let artifact_id = "artifact".to_string();
        let mut steps = vec![
            Step::LocalCommand {
                id: "build".into(),
                name: "Maven 构建".into(),
                shell: LocalShell::PowerShell,
                command: self.values[9].trim().into(),
                args: vec![],
                cwd: None,
                env: BTreeMap::new(),
                timeout_secs: Some(1_800),
            },
            Step::Artifact {
                id: artifact_id.clone(),
                name: "锁定部署 JAR".into(),
                pattern: self.values[10].trim().into(),
                excludes: vec![
                    "*-sources.jar".into(),
                    "*-javadoc.jar".into(),
                    "*-tests.jar".into(),
                    "original-*.jar".into(),
                ],
            },
            Step::Upload {
                id: "upload".into(),
                name: "上传并原子替换".into(),
                artifact_id,
                remote_path: self.values[11].trim().into(),
                mode: UploadMode::AtomicReplace,
                timeout_secs: 600,
            },
        ];
        if !self.values[12].trim().is_empty() {
            steps.push(Step::RemoteCommand {
                id: "deploy".into(),
                name: "执行部署命令".into(),
                command: self.values[12].trim().into(),
                timeout_secs: Some(300),
            });
        }
        if log_check_configured {
            steps.push(Step::RemoteLogCheck {
                id: "startup-log".into(),
                name: "启动日志检查".into(),
                path: self.values[14].trim().into(),
                success_marker: self.values[15].trim().into(),
                attempts: 40,
                timeout_secs: 5,
                interval_secs: 3,
            });
        }
        if !self.values[13].trim().is_empty() {
            steps.push(Step::HttpCheck {
                id: "health".into(),
                name: "HTTP 健康检查".into(),
                url: self.values[13].trim().into(),
                expected_status: 200,
                body_contains: None,
                attempts: 20,
                timeout_secs: 5,
                interval_secs: 3,
            });
        }
        let mut rollback_steps = Vec::new();
        if !self.values[12].trim().is_empty() {
            rollback_steps.push(Step::RemoteCommand {
                id: "rollback-deploy".into(),
                name: "回滚后重启".into(),
                command: self.values[12].trim().into(),
                timeout_secs: Some(300),
            });
        }
        if log_check_configured {
            rollback_steps.push(Step::RemoteLogCheck {
                id: "rollback-log".into(),
                name: "回滚启动日志检查".into(),
                path: self.values[14].trim().into(),
                success_marker: self.values[15].trim().into(),
                attempts: 40,
                timeout_secs: 5,
                interval_secs: 3,
            });
        }
        if !self.values[13].trim().is_empty() {
            rollback_steps.push(Step::HttpCheck {
                id: "rollback-health".into(),
                name: "回滚后健康检查".into(),
                url: self.values[13].trim().into(),
                expected_status: 200,
                body_contains: None,
                attempts: 20,
                timeout_secs: 5,
                interval_secs: 3,
            });
        }
        Ok((
            Project {
                id: project_id,
                name: self.values[0].trim().into(),
                root,
                environments: vec![Environment {
                    id: env_id.clone(),
                    name: self.values[2].trim().into(),
                    kind,
                    host: self.values[4].trim().into(),
                    port,
                    username: self.values[6].trim().into(),
                    credential_id: self.values[7].trim().into(),
                }],
                pipelines: vec![Pipeline {
                    id: pipeline_id,
                    name: "Maven 一键部署".into(),
                    environment_id: env_id,
                    default_local_timeout_secs: 1_800,
                    default_remote_timeout_secs: 300,
                    steps,
                    rollback_steps,
                    git,
                }],
            },
            self.values[8].clone(),
        ))
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn wizard_fields_match_labels() {
        assert_eq!(Wizard::new().values.len(), FIELD_LABELS.len());
    }

    #[test]
    fn git_selector_keeps_merge_order_and_excludes_target() {
        let local: GitRefSpec = "local:main".parse().unwrap();
        let origin: GitRefSpec = "origin:integration".parse().unwrap();
        let mut selector = GitSelector::new(GitInspection {
            detected: true,
            repository_root: Some(PathBuf::from("C:\\repo")),
            project_relative_root: Some(PathBuf::new()),
            current_branch: Some(local.clone()),
            dirty_files: Vec::new(),
            references: vec![
                GitResolvedRef {
                    reference: local.clone(),
                    full_ref: "refs/heads/main".into(),
                    commit: "a".repeat(40),
                },
                GitResolvedRef {
                    reference: origin.clone(),
                    full_ref: "refs/remotes/origin/integration".into(),
                    commit: "b".repeat(40),
                },
            ],
            defaults: None,
        })
        .unwrap();
        selector.selected = 1;
        selector.toggle_merge();
        assert_eq!(selector.merges, vec![origin]);
        selector.set_target();
        assert!(selector.merges.is_empty());
    }
}
