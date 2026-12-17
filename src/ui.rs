use crate::{
    bridge::{self, Control, Event},
    config::{self, IssueSettings, Project, Provider, Secret, Settings},
};
use anyhow::{Context, Result, bail, ensure};
use native_windows_gui as nwg;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
    System::Threading::CreateMutexW,
};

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
        if status == ERROR_ALREADY_EXISTS {
            bail!("企微代码助手已启动，请从系统托盘打开。");
        }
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

pub fn run() -> Result<()> {
    let _instance = Instance::claim()?;
    nwg::init()?;
    let directory = config::data_dir()?;
    let app = Rc::new(App::build(directory, true)?);
    let weak = Rc::downgrade(&app);
    let binding = nwg::full_bind_event_handler(&app.window.handle, move |event, data, target| {
        if let Some(app) = weak.upgrade() {
            app.event(event, data, target);
        }
    });
    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&binding);
    Ok(())
}

#[derive(Default)]
struct App {
    directory: PathBuf,
    settings: RefCell<Settings>,
    selection: Cell<Option<usize>>,
    control: RefCell<Option<Control>>,
    events: RefCell<Option<mpsc::Receiver<Event>>>,
    exiting: Cell<bool>,
    window: nwg::Window,
    start: nwg::Button,
    stop: nwg::Button,
    save: nwg::Button,
    status: nwg::TextInput,
    pairing: nwg::TextInput,
    bot_id: nwg::TextInput,
    secret: nwg::TextInput,
    codex_exe: nwg::TextInput,
    codex_home: nwg::TextInput,
    model: nwg::TextInput,
    choose_exe: nwg::Button,
    projects: nwg::ComboBox<String>,
    new_project: nwg::Button,
    remove_project: nwg::Button,
    default_project: nwg::CheckBox,
    project_name: nwg::TextInput,
    project_folder: nwg::TextInput,
    choose_folder: nwg::Button,
    provider: nwg::ComboBox<String>,
    origin: nwg::TextInput,
    repository: nwg::TextInput,
    token: nwg::TextInput,
    allow_create: nwg::CheckBox,
    folder_dialog: nwg::FileDialog,
    exe_dialog: nwg::FileDialog,
    timer: nwg::AnimationTimer,
    tray: nwg::TrayNotification,
    icon: nwg::Icon,
    tray_menu: nwg::Menu,
    tray_open: nwg::MenuItem,
    tray_start: nwg::MenuItem,
    tray_stop: nwg::MenuItem,
    tray_exit: nwg::MenuItem,
    _labels: Vec<nwg::Label>,
}

impl App {
    fn build(directory: PathBuf, visible: bool) -> Result<Self> {
        let settings = config::read_json(&directory.join("config.json"))?;
        let mut app = Self {
            directory,
            settings: RefCell::new(settings),
            ..Default::default()
        };
        let mut flags = nwg::WindowFlags::WINDOW | nwg::WindowFlags::MINIMIZE_BOX;
        if visible {
            flags |= nwg::WindowFlags::VISIBLE;
        }
        nwg::Icon::builder()
            .source_system(Some(nwg::OemIcon::Information))
            .build(&mut app.icon)?;
        nwg::Window::builder()
            .title("企微代码助手")
            .size((704, 620))
            .center(true)
            .icon(Some(&app.icon))
            .flags(flags)
            .build(&mut app.window)?;
        let window = &app.window;
        button(window, "启动服务", 20, 18, 106, &mut app.start)?;
        button(window, "停止服务", 134, 18, 106, &mut app.stop)?;
        button(window, "保存设置", 574, 18, 108, &mut app.save)?;
        label(window, "服务状态", 20, 58, 92, &mut app._labels)?;
        edit(window, 112, 54, 570, false, &mut app.status)?;
        app.status.set_readonly(true);
        label(window, "企微绑定", 20, 93, 92, &mut app._labels)?;
        edit(window, 112, 89, 570, false, &mut app.pairing)?;
        app.pairing.set_readonly(true);

        label(window, "企微与 Codex", 20, 134, 190, &mut app._labels)?;
        label(window, "Bot ID", 32, 164, 80, &mut app._labels)?;
        edit(window, 112, 160, 235, false, &mut app.bot_id)?;
        label(window, "Bot Secret", 368, 164, 98, &mut app._labels)?;
        edit(window, 460, 160, 222, true, &mut app.secret)?;
        label(window, "Codex 程序", 32, 201, 80, &mut app._labels)?;
        edit(window, 112, 197, 477, false, &mut app.codex_exe)?;
        button(window, "浏览…", 595, 196, 87, &mut app.choose_exe)?;
        label(window, "配置目录", 32, 238, 80, &mut app._labels)?;
        edit(window, 112, 234, 235, false, &mut app.codex_home)?;
        label(window, "模型通道", 368, 238, 98, &mut app._labels)?;
        edit(window, 460, 234, 222, false, &mut app.model)?;
        label(
            window,
            "Codex 选项留空时，使用自动检测和本机默认配置。",
            112,
            265,
            570,
            &mut app._labels,
        )?;

        label(window, "本地项目", 20, 309, 90, &mut app._labels)?;
        nwg::ComboBox::builder()
            .parent(window)
            .position((112, 303))
            .size((235, 180))
            .build(&mut app.projects)?;
        button(window, "添加项目", 367, 303, 104, &mut app.new_project)?;
        button(window, "移除项目", 480, 303, 104, &mut app.remove_project)?;
        label(window, "项目名称", 32, 346, 80, &mut app._labels)?;
        edit(window, 112, 342, 235, false, &mut app.project_name)?;
        nwg::CheckBox::builder()
            .parent(window)
            .position((368, 341))
            .size((200, 28))
            .text("设为默认项目")
            .build(&mut app.default_project)?;
        label(window, "项目路径", 32, 383, 80, &mut app._labels)?;
        edit(window, 112, 379, 477, false, &mut app.project_folder)?;
        button(window, "浏览…", 595, 378, 87, &mut app.choose_folder)?;
        label(window, "Issue 平台", 32, 419, 80, &mut app._labels)?;
        nwg::ComboBox::builder()
            .parent(window)
            .position((112, 413))
            .size((235, 132))
            .collection(vec!["关闭".into(), "GitHub".into(), "GitLab".into()])
            .build(&mut app.provider)?;
        nwg::CheckBox::builder()
            .parent(window)
            .position((368, 412))
            .size((226, 28))
            .text("允许在企微创建 Issue")
            .build(&mut app.allow_create)?;
        label(window, "仓库全名", 32, 455, 80, &mut app._labels)?;
        edit(window, 112, 451, 235, false, &mut app.repository)?;
        label(window, "GitLab 地址", 368, 455, 98, &mut app._labels)?;
        edit(window, 460, 451, 222, false, &mut app.origin)?;
        label(window, "访问令牌", 32, 492, 80, &mut app._labels)?;
        edit(window, 112, 488, 570, true, &mut app.token)?;
        label(
            window,
            "仓库全名示例：owner/repo。已保存的 Secret 和令牌留空即保留。",
            112,
            523,
            570,
            &mut app._labels,
        )?;
        label(
            window,
            "设置存储于本机。服务运行时保存的设置会在下次启动时生效。",
            20,
            577,
            660,
            &mut app._labels,
        )?;

        nwg::FileDialog::builder()
            .title("选择本地项目目录")
            .action(nwg::FileDialogAction::OpenDirectory)
            .build(&mut app.folder_dialog)?;
        nwg::FileDialog::builder()
            .title("选择 codex.exe")
            .action(nwg::FileDialogAction::Open)
            .filters("程序(*.exe)")
            .build(&mut app.exe_dialog)?;
        nwg::AnimationTimer::builder()
            .parent(window)
            .interval(Duration::from_millis(250))
            .active(true)
            .build(&mut app.timer)?;
        nwg::TrayNotification::builder()
            .parent(window)
            .icon(Some(&app.icon))
            .tip(Some("企微代码助手：已停止"))
            .build(&mut app.tray)?;
        nwg::Menu::builder()
            .popup(true)
            .parent(window)
            .build(&mut app.tray_menu)?;
        nwg::MenuItem::builder()
            .text("打开设置")
            .parent(&app.tray_menu)
            .build(&mut app.tray_open)?;
        nwg::MenuItem::builder()
            .text("启动服务")
            .parent(&app.tray_menu)
            .build(&mut app.tray_start)?;
        nwg::MenuItem::builder()
            .text("停止服务")
            .parent(&app.tray_menu)
            .build(&mut app.tray_stop)?;
        nwg::MenuItem::builder()
            .text("退出")
            .parent(&app.tray_menu)
            .build(&mut app.tray_exit)?;

        {
            let settings = app.settings.borrow();
            app.bot_id.set_text(&settings.bot_id);
            app.codex_exe
                .set_text(&settings.codex_exe.to_string_lossy());
            app.codex_home
                .set_text(&settings.codex_home.to_string_lossy());
            app.model.set_text(&settings.model_provider);
        }
        let first = (!app.settings.borrow().projects.is_empty()).then_some(0);
        app.project_list(first);
        app.status("已停止");
        app.running(false);
        Ok(app)
    }

    fn event(&self, event: nwg::Event, data: nwg::EventData, target: nwg::ControlHandle) {
        use nwg::Event as E;
        let result = match event {
            E::OnWindowClose if target == self.window.handle => {
                if let nwg::EventData::OnWindowClose(data) = data {
                    data.close(false);
                }
                self.window.set_visible(false);
                Ok(())
            }
            E::OnContextMenu if target == self.tray.handle => {
                let (x, y) = nwg::GlobalCursor::position();
                self.tray_menu.popup(x, y);
                Ok(())
            }
            E::OnMousePress(nwg::MousePressEvent::MousePressLeftUp)
                if target == self.tray.handle =>
            {
                self.open();
                Ok(())
            }
            E::OnMenuItemSelected | E::OnButtonClick if target == self.tray_open.handle => {
                self.open();
                Ok(())
            }
            E::OnMenuItemSelected | E::OnButtonClick
                if target == self.tray_start.handle || target == self.start.handle =>
            {
                self.start()
            }
            E::OnMenuItemSelected | E::OnButtonClick
                if target == self.tray_stop.handle || target == self.stop.handle =>
            {
                self.stop(false);
                Ok(())
            }
            E::OnMenuItemSelected if target == self.tray_exit.handle => {
                self.stop(true);
                Ok(())
            }
            E::OnButtonClick if target == self.save.handle => self.save(true),
            E::OnButtonClick if target == self.new_project.handle => self.new_project(),
            E::OnButtonClick if target == self.remove_project.handle => self.remove_project(),
            E::OnButtonClick if target == self.choose_folder.handle => {
                choose(&self.folder_dialog, &self.window, &self.project_folder)
            }
            E::OnButtonClick if target == self.choose_exe.handle => {
                choose(&self.exe_dialog, &self.window, &self.codex_exe)
            }
            E::OnComboxBoxSelection if target == self.projects.handle => self.switch_project(),
            E::OnComboxBoxSelection if target == self.provider.handle => {
                self.provider_fields();
                Ok(())
            }
            E::OnTimerTick if target == self.timer.handle => {
                self.poll();
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            nwg::modal_error_message(&self.window, "企微代码助手", &format!("{error:#}"));
        }
    }

    fn open(&self) {
        self.window.set_visible(true);
        self.window.set_focus();
    }

    fn project_list(&self, selected: Option<usize>) {
        self.projects.set_collection(
            self.settings
                .borrow()
                .projects
                .iter()
                .map(|item| item.name.clone())
                .collect(),
        );
        self.projects.set_selection(selected);
        self.load_project(selected);
    }

    fn load_project(&self, selected: Option<usize>) {
        self.selection.set(selected);
        let settings = self.settings.borrow();
        let project = selected.and_then(|index| settings.projects.get(index));
        let blank = Project::default();
        let item = project.unwrap_or(&blank);
        self.project_name.set_text(&item.name);
        self.project_folder.set_text(&item.folder.to_string_lossy());
        self.origin.set_text(&item.issues.origin);
        self.repository.set_text(&item.issues.repository);
        self.token.set_text("");
        self.provider
            .set_selection(Some(match item.issues.provider {
                Provider::Disabled => 0,
                Provider::GitHub => 1,
                Provider::GitLab => 2,
            }));
        self.allow_create
            .set_check_state(check(item.issues.allow_create));
        self.default_project
            .set_check_state(check(selected == Some(0)));
        self.remove_project.set_enabled(project.is_some());
        self.provider_fields();
    }

    fn current_provider(&self) -> Provider {
        match self.provider.selection() {
            Some(1) => Provider::GitHub,
            Some(2) => Provider::GitLab,
            _ => Provider::Disabled,
        }
    }

    fn provider_fields(&self) {
        let provider = self.current_provider();
        self.origin.set_enabled(provider == Provider::GitLab);
        self.repository.set_enabled(provider != Provider::Disabled);
        self.token.set_enabled(provider != Provider::Disabled);
        self.allow_create
            .set_enabled(provider != Provider::Disabled);
    }

    fn switch_project(&self) -> Result<()> {
        let next = self.projects.selection();
        if next == self.selection.get() {
            return Ok(());
        }
        if self.project_dirty() {
            self.projects.set_selection(self.selection.get());
            bail!("请先保存当前项目的修改");
        }
        self.load_project(next);
        Ok(())
    }

    fn project_dirty(&self) -> bool {
        let settings = self.settings.borrow();
        let blank = Project::default();
        let project = self
            .selection
            .get()
            .and_then(|index| settings.projects.get(index))
            .unwrap_or(&blank);
        project.name != self.project_name.text().trim()
            || project.folder != Path::new(self.project_folder.text().trim())
            || project.issues.provider != self.current_provider()
            || project.issues.origin != self.origin.text().trim()
            || project.issues.repository != self.repository.text().trim()
            || project.issues.allow_create
                != (self.allow_create.check_state() == nwg::CheckBoxState::Checked)
            || (self.selection.get() != Some(0)
                && self.default_project.check_state() == nwg::CheckBoxState::Checked)
            || !self.token.text().is_empty()
    }

    fn new_project(&self) -> Result<()> {
        if self.project_dirty() {
            bail!("请先保存当前项目的修改");
        }
        self.projects.set_selection(None);
        self.load_project(None);
        self.project_name.set_focus();
        Ok(())
    }

    fn remove_project(&self) -> Result<()> {
        let Some(index) = self.selection.get() else {
            return Ok(());
        };
        let mut settings = self.settings.borrow().clone();
        settings.projects.remove(index);
        config::write_json(&self.directory.join("config.json"), &settings)?;
        let next = (!settings.projects.is_empty())
            .then_some(index.min(settings.projects.len().saturating_sub(1)));
        self.settings.replace(settings);
        self.project_list(next);
        Ok(())
    }

    fn save(&self, show_result: bool) -> Result<()> {
        let mut settings = self.settings.borrow().clone();
        let bot_id = self.bot_id.text().trim().to_owned();
        let secret = self.secret.text();
        if !secret.trim().is_empty() {
            settings.bot_secret = Some(Secret::encrypt(secret.trim())?);
        } else if settings.bot_id != bot_id {
            settings.bot_secret = None;
        }
        settings.bot_id = bot_id;
        settings.codex_exe = PathBuf::from(self.codex_exe.text().trim());
        settings.codex_home = PathBuf::from(self.codex_home.text().trim());
        settings.model_provider = self.model.text().trim().to_owned();
        let mut selected = self.selection.get();
        if selected.is_some() || self.project_dirty() {
            let project = self.capture_project(&settings)?;
            let index = selected.unwrap_or(settings.projects.len());
            ensure!(
                !settings
                    .projects
                    .iter()
                    .enumerate()
                    .any(|(other, item)| other != index
                        && item.name.eq_ignore_ascii_case(&project.name)),
                "项目名称已存在"
            );
            if selected.is_some() {
                settings.projects[index] = project;
            } else {
                settings.projects.push(project);
            }
            selected = Some(index);
            if index > 0 && self.default_project.check_state() == nwg::CheckBoxState::Checked {
                let project = settings.projects.remove(index);
                settings.projects.insert(0, project);
                selected = Some(0);
            }
        }
        config::write_json(&self.directory.join("config.json"), &settings)?;
        self.settings.replace(settings);
        self.secret.set_text("");
        self.project_list(selected);
        if show_result {
            nwg::modal_info_message(&self.window, "企微代码助手", "设置已保存到本机。");
        }
        Ok(())
    }

    fn capture_project(&self, settings: &Settings) -> Result<Project> {
        let name = self.project_name.text().trim().to_owned();
        let folder = PathBuf::from(self.project_folder.text().trim());
        ensure!(
            !name.is_empty() && !name.contains(['\r', '\n']) && name.chars().count() <= 80,
            "请填写不超过 80 字的项目名称"
        );
        ensure!(
            folder.is_absolute() && folder.is_dir(),
            "请选择存在的本地项目目录"
        );
        let provider = self.current_provider();
        let mut issues = IssueSettings::default();
        if provider != Provider::Disabled {
            issues.provider = provider;
            if provider == Provider::GitLab {
                issues.origin = self.origin.text().trim().to_owned();
            }
            issues.repository = self.repository.text().trim().to_owned();
            issues.allow_create = self.allow_create.check_state() == nwg::CheckBoxState::Checked;
            let token = self.token.text();
            if !token.trim().is_empty() {
                issues.token = Some(Secret::encrypt(token.trim())?);
            } else if let Some(previous) = self
                .selection
                .get()
                .and_then(|index| settings.projects.get(index))
                .map(|item| &item.issues)
            {
                if previous.provider == provider
                    && previous.origin == issues.origin
                    && previous.repository == issues.repository
                {
                    issues.token.clone_from(&previous.token);
                }
            }
            issues.validate()?;
        }
        Ok(Project {
            name,
            folder,
            issues,
        })
    }

    fn start(&self) -> Result<()> {
        if self.control.borrow().is_some() {
            return Ok(());
        }
        self.save(false)?;
        let (send, receive) = mpsc::channel();
        let control = bridge::start(self.settings.borrow().clone(), self.directory.clone(), send)?;
        self.events.replace(Some(receive));
        self.control.replace(Some(control));
        self.pairing.set_text("");
        self.status("正在启动服务");
        self.running(true);
        Ok(())
    }

    fn stop(&self, exit: bool) {
        if exit {
            self.exiting.set(true);
        }
        if let Some(control) = self.control.borrow_mut().as_mut() {
            control.stop();
            self.stop.set_enabled(false);
            self.tray_stop.set_enabled(false);
            self.status("正在停止服务");
        } else if exit {
            nwg::stop_thread_dispatch();
        }
    }

    fn poll(&self) {
        loop {
            let event = self
                .events
                .borrow()
                .as_ref()
                .and_then(|rx| rx.try_recv().ok());
            match event {
                Some(Event::Status(status)) => self.status(&status),
                Some(Event::Pairing(code)) => {
                    let display = if code.is_empty() {
                        "已绑定".to_owned()
                    } else {
                        format!("私聊机器人并发送 /绑定 {code}")
                    };
                    self.pairing.set_text(&display);
                }
                Some(Event::Finished(problem)) => {
                    self.events.replace(None);
                    self.control.replace(None);
                    self.pairing.set_text("");
                    self.running(false);
                    self.status(&problem.unwrap_or_else(|| "已停止".to_owned()));
                    if self.exiting.get() {
                        nwg::stop_thread_dispatch();
                    }
                }
                None => break,
            }
        }
    }

    fn status(&self, text: &str) {
        self.status.set_text(text);
        let tip: String = format!("企微代码助手：{text}").chars().take(100).collect();
        self.tray.set_tip(&tip);
    }

    fn running(&self, running: bool) {
        self.start.set_enabled(!running);
        self.stop.set_enabled(running);
        self.tray_start.set_enabled(!running);
        self.tray_stop.set_enabled(running);
    }
}

fn check(value: bool) -> nwg::CheckBoxState {
    if value {
        nwg::CheckBoxState::Checked
    } else {
        nwg::CheckBoxState::Unchecked
    }
}

fn choose(dialog: &nwg::FileDialog, window: &nwg::Window, field: &nwg::TextInput) -> Result<()> {
    if dialog.run(Some(window)) {
        field.set_text(&dialog.get_selected_item()?.to_string_lossy());
    }
    Ok(())
}

fn label(
    window: &nwg::Window,
    text: &str,
    x: i32,
    y: i32,
    width: i32,
    store: &mut Vec<nwg::Label>,
) -> Result<()> {
    let mut label = nwg::Label::default();
    nwg::Label::builder()
        .parent(window)
        .text(text)
        .position((x, y))
        .size((width, 24))
        .build(&mut label)?;
    store.push(label);
    Ok(())
}

fn button(
    window: &nwg::Window,
    text: &str,
    x: i32,
    y: i32,
    width: i32,
    out: &mut nwg::Button,
) -> Result<()> {
    nwg::Button::builder()
        .parent(window)
        .text(text)
        .position((x, y))
        .size((width, 29))
        .build(out)?;
    Ok(())
}

fn edit(
    window: &nwg::Window,
    x: i32,
    y: i32,
    width: i32,
    password: bool,
    out: &mut nwg::TextInput,
) -> Result<()> {
    nwg::TextInput::builder()
        .parent(window)
        .position((x, y))
        .size((width, 27))
        .password(password.then_some('●'))
        .build(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_window_saves_issue_settings_and_can_reopen_them() -> Result<()> {
        nwg::init()?;
        let directory = tempfile::tempdir()?;
        let app = App::build(directory.path().to_owned(), false)?;
        app.bot_id.set_text("bot-fixture");
        app.secret.set_text("local-test-password");
        app.project_name.set_text("sample");
        app.project_folder
            .set_text(&directory.path().to_string_lossy());
        app.provider.set_selection(Some(1));
        app.provider_fields();
        app.repository.set_text("example/sample");
        app.token.set_text("local-test-token");
        app.allow_create
            .set_check_state(nwg::CheckBoxState::Checked);
        app.save(false)?;
        drop(app);
        let app = App::build(directory.path().to_owned(), false)?;
        assert_eq!(app.bot_id.text(), "bot-fixture");
        assert_eq!(app.current_provider(), Provider::GitHub);
        assert_eq!(app.repository.text(), "example/sample");
        assert_eq!(app.allow_create.check_state(), nwg::CheckBoxState::Checked);
        assert!(app.secret.text().is_empty() && app.token.text().is_empty());
        Ok(())
    }
}
