use crate::{
    bridge::{self, Control, Event},
    codex::{Codex, Model},
    config::{self, Secret, Settings},
    instructions, startup, updates,
};
use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{self, IconData, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, KillTimer, PostMessageW, SW_RESTORE, SW_SHOW,
        SetForegroundWindow, SetTimer, ShowWindow, WM_PAINT,
    },
};

mod appearance;
mod layout;

const TITLE: &str = "企微助手";
const ICON: &[u8] = include_bytes!("../assets/assistant.ico");
const POLL_INTERVAL: Duration = Duration::from_millis(200);

fn versioned_title() -> String {
    format!("{TITLE} v{}", updates::CURRENT_VERSION)
}

struct Instance(HANDLE);

impl Instance {
    fn claim() -> Result<Self> {
        let name: Vec<_> = "Local\\WeComCodeAssistant.Rust.Tray"
            .encode_utf16()
            .chain([0])
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let status = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("无法启动托盘程序");
        }
        let instance = Self(handle);
        ensure!(
            status != ERROR_ALREADY_EXISTS,
            "企微助手已经启动，可以从托盘打开。"
        );
        Ok(instance)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct HiddenWindowWake {
    window: HWND,
    timer: usize,
}

impl HiddenWindowWake {
    fn new(window: HWND) -> Result<Self> {
        let timer = unsafe {
            SetTimer(
                window,
                0x5743,
                POLL_INTERVAL.as_millis() as u32,
                Some(Self::tick),
            )
        };
        if timer == 0 {
            return Err(std::io::Error::last_os_error()).context("无法启动托盘状态轮询");
        }
        Ok(Self { window, timer })
    }

    unsafe extern "system" fn tick(window: HWND, _: u32, _: usize, _: u32) {
        unsafe {
            // Hidden windows don't receive the normal redraws that drive eframe updates.
            if IsWindowVisible(window) == 0 {
                PostMessageW(window, WM_PAINT, 0, 0);
            }
        }
    }
}

impl Drop for HiddenWindowWake {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.window, self.timer);
        }
    }
}

pub fn run() -> Result<()> {
    let _instance = Instance::claim()?;
    native_windows_gui::init()?;
    let directory = config::data_dir()?;
    let settings = config::read_json::<Settings>(&directory.join("config.json"))?;
    let from_logon = std::env::args_os().any(|arg| arg == "--autostart");
    let startup_result = startup::configure(settings.autostart);
    if from_logon && !settings.autostart {
        return Ok(());
    }
    let icon = image::load_from_memory_with_format(ICON, image::ImageFormat::Ico)?.into_rgba8();
    let window = egui::ViewportBuilder::default()
        .with_title(versioned_title())
        .with_inner_size([940.0, 640.0])
        .with_min_inner_size([690.0, 490.0])
        .with_visible(!from_logon)
        .with_active(!from_logon)
        .with_icon(Arc::new(IconData {
            width: icon.width(),
            height: icon.height(),
            rgba: icon.clone().into_raw(),
        }));
    eframe::run_native(
        TITLE,
        eframe::NativeOptions {
            viewport: window,
            ..Default::default()
        },
        Box::new(move |ctx| {
            let native = ctx.window_handle()?.as_raw();
            let RawWindowHandle::Win32(window) = native else {
                return Err(anyhow!("无法取得 Windows 主窗口").into());
            };
            let mut app = App::new(directory, settings, &ctx.egui_ctx);
            app.manage_startup = true;
            if let Err(error) = startup_result {
                app.notify(format!("开机自启设置未能应用：{error:#}"), true);
            }
            let resume = std::env::args_os().any(|arg| arg == "--resume-service");
            app.pending_start = (from_logon || resume) && app.settings.validate_start().is_ok();
            app.hidden = from_logon;
            app._hidden_wake = Some(HiddenWindowWake::new(window.hwnd.get() as HWND)?);
            app.tray = Some(Tray::new(&ctx.egui_ctx, window.hwnd.get(), &icon)?);
            app.sync_tray();
            if let Ok(reason) = std::env::var("WCA_UPDATE_FAILURE") {
                if !reason.is_empty() {
                    app.update_check = UpdateCheck::Finished(Err(anyhow!("更新失败，已恢复旧版：{reason}")));
                }
            }
            updates::signal_ready()?;
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!("无法打开企微助手窗口：{error}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Overview,
    Instructions,
    Connection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Stopped,
    Waiting,
    Starting,
    Connecting,
    Connected,
    Reconnecting,
    Stopping,
    Error,
}

enum TrayAction {
    Open,
    Start,
    Stop,
    Exit,
}

enum UpdateCheck {
    Ready,
    Checking { receiver: mpsc::Receiver<UpdateEvent>, percent: Option<u8> },
    Finished(Result<updates::Check>),
}

enum UpdateEvent {
    Downloading(u8),
    Done(Result<updates::Check>),
}

struct Tray {
    icon: TrayIcon,
    start: MenuItem,
    stop: MenuItem,
    events: mpsc::Receiver<TrayAction>,
}

impl Tray {
    fn new(ctx: &egui::Context, native: isize, icon: &image::RgbaImage) -> Result<Self> {
        let menu = Menu::new();
        let title = versioned_title();
        let version = MenuItem::new(&title, false, None);
        let separator = PredefinedMenuItem::separator();
        let open = MenuItem::new("打开企微助手", true, None);
        let start = MenuItem::new("启动服务", true, None);
        let stop = MenuItem::new("停止服务", false, None);
        let exit = MenuItem::new("退出", true, None);
        menu.append_items(&[&version, &separator, &open, &start, &stop, &exit])?;
        let (sender, events) = mpsc::channel();
        let click_sender = sender.clone();
        let click_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                reveal(native);
                let _ = click_sender.send(TrayAction::Open);
                click_ctx.request_repaint();
            }
        }));
        let menu_ctx = ctx.clone();
        let (open_id, start_id, stop_id, exit_id) = (
            open.id().clone(),
            start.id().clone(),
            stop.id().clone(),
            exit.id().clone(),
        );
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = if event.id == open_id {
                reveal(native);
                TrayAction::Open
            } else if event.id == start_id {
                TrayAction::Start
            } else if event.id == stop_id {
                TrayAction::Stop
            } else if event.id == exit_id {
                TrayAction::Exit
            } else {
                return;
            };
            let _ = sender.send(action);
            menu_ctx.request_repaint();
        }));
        let resized = image::imageops::resize(icon, 32, 32, image::imageops::FilterType::Lanczos3);
        let icon = TrayIconBuilder::new()
            .with_tooltip(&title)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(tray_icon::Icon::from_rgba(resized.into_raw(), 32, 32)?)
            .build()?;
        Ok(Self {
            icon,
            start,
            stop,
            events,
        })
    }
}

fn reveal(native: isize) {
    let hwnd = native as _;
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            ShowWindow(hwnd, SW_SHOW);
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
}

struct Draft {
    bot_id: String,
    bot_secret: String,
    instructions: String,
    codex_exe: String,
    codex_home: String,
    model_provider: String,
    model: String,
    effort: String,
    autostart: bool,
}

impl Draft {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            bot_id: settings.bot_id.clone(),
            bot_secret: String::new(),
            instructions: instructions::editor_text(settings),
            codex_exe: settings.codex_exe.to_string_lossy().into_owned(),
            codex_home: settings.codex_home.to_string_lossy().into_owned(),
            model_provider: settings.model_provider.clone(),
            model: settings.codex_model.clone(),
            effort: settings.reasoning_effort.clone(),
            autostart: settings.autostart,
        }
    }

    fn connection(&self, settings: &mut Settings) {
        settings.codex_exe = PathBuf::from(self.codex_exe.trim());
        settings.codex_home = PathBuf::from(self.codex_home.trim());
        settings.model_provider = self.model_provider.trim().to_owned();
        settings.codex_model = self.model.trim().to_owned();
        settings.reasoning_effort = self.effort.trim().to_owned();
    }

    fn apply(&self, previous: &Settings) -> Result<Settings> {
        let mut settings = previous.clone();
        let id = self.bot_id.trim();
        let secret = self.bot_secret.trim();
        if !secret.is_empty() {
            settings.bot_secret = Some(Secret::encrypt(secret)?);
        } else if settings.bot_id != id {
            settings.bot_secret = None;
        }
        settings.bot_id = id.to_owned();
        settings.instructions = self.instructions.trim().to_owned();
        ensure!(
            settings.instructions.chars().count() <= 12_000,
            "助手指令超过 12000 字"
        );
        settings.sources = instructions::sources(&settings.instructions, &settings.sources)?;
        settings.autostart = self.autostart;
        self.connection(&mut settings);
        Ok(settings)
    }
}

struct Notice {
    text: String,
    error: bool,
}

struct App {
    directory: PathBuf,
    settings: Settings,
    draft: Draft,
    page: Page,
    phase: Phase,
    detail: String,
    dirty: bool,
    pairing: Option<String>,
    bound: bool,
    notice: Option<Notice>,
    control: Option<Control>,
    events: Option<mpsc::Receiver<Event>>,
    models: Vec<Model>,
    model_events: Option<mpsc::Receiver<Result<Vec<Model>>>>,
    update_check: UpdateCheck,
    pending_start: bool,
    last_probe: Option<Instant>,
    manage_startup: bool,
    exiting: bool,
    hidden: bool,
    _hidden_wake: Option<HiddenWindowWake>,
    tray: Option<Tray>,
}

impl App {
    fn new(directory: PathBuf, settings: Settings, ctx: &egui::Context) -> Self {
        appearance::install(ctx);
        let draft = Draft::from_settings(&settings);
        Self {
            directory,
            settings,
            draft,
            page: Page::Overview,
            phase: Phase::Stopped,
            detail: String::new(),
            dirty: false,
            pairing: None,
            bound: false,
            notice: None,
            control: None,
            events: None,
            models: Vec::new(),
            model_events: None,
            update_check: UpdateCheck::Ready,
            pending_start: false,
            last_probe: None,
            manage_startup: false,
            exiting: false,
            hidden: false,
            _hidden_wake: None,
            tray: None,
        }
    }

    fn set_page(&mut self, page: Page) {
        self.page = page;
        self.notice = None;
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
        });
    }

    fn configured(&self) -> bool {
        !self.settings.bot_id.is_empty() && self.settings.bot_secret.is_some()
    }

    fn selected_model(&self) -> Option<&Model> {
        if self.draft.model.is_empty() {
            self.models.iter().find(|model| model.is_default)
        } else {
            self.models
                .iter()
                .find(|model| model.id == self.draft.model)
        }
    }

    fn select_model(&mut self, id: String) {
        if id == self.draft.model {
            return;
        }
        self.draft.model = id;
        if let Some(model) = self.selected_model() {
            if !model.efforts.contains(&self.draft.effort) {
                self.draft.effort.clear();
            }
        }
        self.dirty = true;
    }

    fn save(&mut self) -> Result<()> {
        let settings = self.draft.apply(&self.settings)?;
        if let Some(model) = self.selected_model() {
            ensure!(
                settings.reasoning_effort.is_empty()
                    || model.efforts.is_empty()
                    || model.efforts.contains(&settings.reasoning_effort),
                "当前模型不支持已选的思考强度，请重选。"
            );
        }
        config::write_json(&self.directory.join("config.json"), &settings)?;
        self.settings = settings;
        self.dirty = false;
        self.draft.bot_secret.clear();
        if !self.settings.autostart && self.pending_start {
            self.pending_start = false;
            self.phase = Phase::Stopped;
            self.sync_tray();
        }
        if self.manage_startup {
            startup::configure(self.settings.autostart)
                .context("本地设置已保存，开机自启更新失败")?;
        }
        self.notify(
            if self.control.is_some() {
                "已保存，重启服务后生效。"
            } else {
                "已保存到本机。"
            },
            false,
        );
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if self.control.is_some() {
            return Ok(());
        }
        if self.dirty {
            self.save()?;
        }
        self.pending_start = false;
        self.start_saved()
    }

    fn start_saved(&mut self) -> Result<()> {
        let (sender, receiver) = mpsc::channel();
        let control = bridge::start(self.settings.clone(), self.directory.clone(), sender)?;
        self.control = Some(control);
        self.events = Some(receiver);
        self.phase = Phase::Starting;
        self.detail.clear();
        self.pairing = None;
        self.bound = false;
        self.sync_tray();
        Ok(())
    }

    fn stop(&mut self) {
        self.pending_start = false;
        if let Some(control) = &mut self.control {
            control.stop();
            self.phase = Phase::Stopping;
        } else {
            self.phase = Phase::Stopped;
        }
        self.sync_tray();
    }

    fn sync_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.start
                .set_enabled(!self.pending_start && self.control.is_none());
            tray.stop.set_enabled(
                self.pending_start || (self.control.is_some() && self.phase != Phase::Stopping),
            );
            let _ = tray
                .icon
                .set_tooltip(Some(format!("{} · {}", versioned_title(), self.phase.title())));
        }
    }

    fn fetch_models(&mut self, ctx: &egui::Context) -> Result<()> {
        if self.model_events.is_some() {
            return Ok(());
        }
        let mut settings = self.settings.clone();
        self.draft.connection(&mut settings);
        settings.codex_model.clear();
        settings.reasoning_effort.clear();
        let directory = self.directory.clone();
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("codex-models".into())
            .spawn(move || {
                let result = (|| -> Result<Vec<Model>> {
                    std::fs::create_dir_all(&directory)?;
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async {
                        Codex::start(&settings, &directory)
                            .await?
                            .available_models()
                            .await
                    })
                })();
                let _ = sender.send(result);
                ctx.request_repaint();
            })?;
        self.model_events = Some(receiver);
        self.notice = None;
        Ok(())
    }

    fn check_for_updates(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("check-updates".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("无法启动更新检查")
                    .and_then(|runtime| runtime.block_on(updates::check_and_download(|percent| {
                        let _ = sender.send(UpdateEvent::Downloading(percent));
                        ctx.request_repaint();
                    })));
                let _ = sender.send(UpdateEvent::Done(result));
                ctx.request_repaint();
            });
        self.update_check = match worker {
            Ok(_) => UpdateCheck::Checking { receiver, percent: None },
            Err(error) => UpdateCheck::Finished(Err(anyhow!("无法启动更新检查：{error}"))),
        };
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let UpdateCheck::Checking { receiver, percent } = &mut self.update_check {
            match receiver.try_recv() {
                Ok(UpdateEvent::Downloading(value)) => *percent = Some(value),
                Ok(UpdateEvent::Done(result)) => self.update_check = UpdateCheck::Finished(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.update_check =
                        UpdateCheck::Finished(Err(anyhow!("更新检查已中断，请重试")));
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if !self.dirty && !self.exiting && matches!(self.update_check, UpdateCheck::Finished(Ok(updates::Check::Downloaded(_)))) {
            if let UpdateCheck::Finished(Ok(updates::Check::Downloaded(package))) =
                std::mem::replace(&mut self.update_check, UpdateCheck::Ready)
            {
                let resume = self.pending_start || (self.control.is_some() && self.phase != Phase::Stopping);
                match package.install(resume) {
                    Ok(()) => {
                        self.exiting = true;
                        self.stop();
                        return;
                    }
                    Err(err) => self.update_check = UpdateCheck::Finished(Err(err)),
                }
            }
        }
        if self.pending_start
            && self
                .last_probe
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(5))
        {
            self.last_probe = Some(Instant::now());
            if Codex::runtime_ready(&self.settings) {
                self.pending_start = false;
                if let Err(error) = self.start_saved() {
                    self.phase = Phase::Error;
                    self.detail = format!("{error:#}");
                }
            } else {
                self.phase = Phase::Waiting;
            }
            self.sync_tray();
        }
        if let Some(result) = self.model_events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.model_events = None;
            match result {
                Ok(models) => {
                    self.models = models;
                    if self.models.is_empty() {
                        self.notify("本机 Codex 没有返回模型，可以手动填写。", false);
                    }
                }
                Err(error) => self.notify(format!("读取模型失败：{error:#}"), true),
            }
        }
        while let Some(event) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match event {
                Event::ReplyWarning(message) => self.notify(message, true),
                Event::Status(status) => {
                    self.phase = match status.as_str() {
                        "正在启动 Codex" => Phase::Starting,
                        "正在连接企业微信" => Phase::Connecting,
                        "企微已连接" => Phase::Connected,
                        "企微连接中断，正在重连" => Phase::Reconnecting,
                        _ => self.phase,
                    };
                }
                Event::Pairing(code) => {
                    self.bound = code.is_empty();
                    self.pairing = (!code.is_empty()).then(|| format!("/绑定 {code}"));
                }
                Event::Finished(error) => {
                    self.control = None;
                    self.events = None;
                    self.bound = false;
                    self.pairing = None;
                    self.phase = if error.is_some() {
                        Phase::Error
                    } else {
                        Phase::Stopped
                    };
                    self.detail = error.unwrap_or_default();
                }
            }
            self.sync_tray();
        }
        while let Some(event) = self
            .tray
            .as_ref()
            .and_then(|tray| tray.events.try_recv().ok())
        {
            match event {
                TrayAction::Open => {
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::Start if self.exiting => {}
                TrayAction::Start => {
                    if let Err(error) = self.start() {
                        self.phase = Phase::Error;
                        self.detail = format!("{error:#}");
                    }
                }
                TrayAction::Stop => self.stop(),
                TrayAction::Exit => {
                    self.exiting = true;
                    self.stop();
                }
            }
        }
    }
}

impl Phase {
    fn title(self) -> &'static str {
        match self {
            Self::Stopped => "服务已停止",
            Self::Waiting => "等待本机 Codex",
            Self::Starting => "正在启动",
            Self::Connecting => "正在连接企微",
            Self::Connected => "企微已连接",
            Self::Reconnecting => "正在重新连接",
            Self::Stopping => "正在停止",
            Self::Error => "服务未能启动",
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.hidden && ctx.cumulative_pass_nr() == 0 {
            // Eframe reveals the root window after the first frame.
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        self.poll(ctx);
        if self.exiting {
            if self.control.is_none() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(POLL_INTERVAL);
            }
            return;
        }
        if ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
        }
        if !self.hidden {
            self.draw(ctx);
        }
        ctx.request_repaint_after(POLL_INTERVAL);
    }
}

fn choose_program() -> Result<Option<PathBuf>> {
    use native_windows_gui as nwg;
    let mut dialog = nwg::FileDialog::default();
    nwg::FileDialog::builder()
        .title("选择 codex.exe")
        .action(nwg::FileDialogAction::Open)
        .filters("程序(*.exe)")
        .build(&mut dialog)?;
    if dialog.run::<nwg::ControlHandle>(None) {
        Ok(Some(PathBuf::from(dialog.get_selected_item()?)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_keeps_existing_defaults_and_saves_model_effort() -> Result<()> {
        let settings = Settings {
            bot_id: "sample".into(),
            bot_secret: Some(Secret::encrypt("fixture")?),
            ..Default::default()
        };
        let mut draft = Draft::from_settings(&settings);
        assert!(draft.autostart);
        assert!(draft.effort.is_empty());
        draft.model = "test-model".into();
        draft.effort = "high".into();
        draft.instructions = "中文回答\n目录 资料 = D:\\docs".into();
        let saved = draft.apply(&settings)?;
        assert_eq!(saved.reasoning_effort, "high");
        assert!(saved.sources[0].has_folder());
        assert_eq!(saved.bot_secret.unwrap().decrypt()?, "fixture");
        draft.bot_id = "different".into();
        assert!(draft.apply(&settings)?.bot_secret.is_none());
        Ok(())
    }
}
