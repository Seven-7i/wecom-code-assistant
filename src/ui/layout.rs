use super::appearance::{
    self as look, BODY, CANVAS, GREEN, HERO, HERO_LINE, HERO_TEXT, LINE, NEUTRAL_WASH, PAPER, RED,
};
use super::{App, Page, Phase, UpdateCheck, choose_program, updates};
use eframe::egui::{
    self, Align, Color32, ComboBox, Context, Frame, Layout, Margin, RichText, ScrollArea, Stroke,
    Ui, Vec2,
};

impl App {
    pub(super) fn draw(&mut self, ctx: &Context) {
        egui::TopBottomPanel::top("toolbar")
            .frame(
                Frame::new()
                    .fill(PAPER)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(32, 12)),
            )
            .show(ctx, |ui| {
                self.toolbar(ui);
            });
        if self.page != Page::Overview {
            egui::TopBottomPanel::bottom("footer")
                .frame(
                    Frame::new()
                        .fill(PAPER)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .inner_margin(Margin::symmetric(30, 10)),
                )
                .show(ctx, |ui| self.save_bar(ui));
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CANVAS))
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .id_salt(self.page as u8)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(Margin {
                                left: 32,
                                right: 32,
                                top: 26,
                                bottom: 26,
                            })
                            .show(ui, |ui| {
                                ui.set_max_width(ui.available_width().min(960.0));
                                match self.page {
                                    Page::Overview => self.overview(ui),
                                    Page::Instructions => self.instructions_page(ui),
                                    Page::Connection => self.connection_page(ui, ctx),
                                }
                            });
                    });
            });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            for (page, text) in [
                (Page::Overview, "概览"),
                (Page::Instructions, "助手指令"),
                (Page::Connection, "连接设置"),
            ] {
                if look::tab(ui, text, self.page == page).clicked() {
                    self.set_page(page);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                look::status(ui, "只读", NEUTRAL_WASH, BODY);
            });
        });
    }

    fn save_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            if let Some(notice) = &self.notice {
                let color = if notice.error { RED } else { GREEN };
                ui.label(RichText::new(&notice.text).size(13.0).color(color));
            } else if self.dirty {
                ui.label(look::hint("有未保存的更改"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if look::button(ui, "保存设置", true).clicked() {
                    if let Err(error) = self.save() {
                        self.notify(format!("{error:#}"), true);
                    }
                }
            });
        });
    }

    fn update_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if let UpdateCheck::Checking { percent, .. } = &self.update_check {
                ui.add(egui::Spinner::new().size(14.0).color(look::BLUE));
                let label = percent.map_or_else(|| "正在检查更新".into(), |p| format!("正在下载更新 {p}%"));
                ui.label(look::hint(&label));
            } else if self.page == Page::Connection
                && !matches!(self.update_check, UpdateCheck::Finished(Ok(updates::Check::Downloaded(_))))
            {
                if look::link(ui, "检查并更新").on_hover_text("发现新版时自动下载并重启助手").clicked() {
                    self.check_for_updates(ui.ctx());
                }
            }
            match &self.update_check {
                UpdateCheck::Finished(Ok(updates::Check::Current)) => {
                    ui.label(look::hint("已是最新版本"));
                }
                UpdateCheck::Finished(Ok(updates::Check::NoRelease)) => {
                    ui.label(look::hint("GitHub 未找到正式发布"));
                }
                UpdateCheck::Finished(Ok(updates::Check::Downloaded(_))) => {
                    ui.label(look::hint("更新已就绪，保存设置后自动重启"));
                }
                UpdateCheck::Finished(Err(error)) => {
                    ui.label(RichText::new(error.to_string()).size(13.0).color(RED));
                }
                _ => {}
            }
        });
    }

    fn overview(&mut self, ui: &mut Ui) {
        Frame::new()
            .fill(HERO)
            .corner_radius(16)
            .inner_margin(Margin::same(26))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                ui.columns_const(|[connection, settings]| {
                    connection.with_layout(Layout::top_down(Align::Min), |ui| {
                        self.connection_status(ui);
                    });
                    Frame::new()
                        .fill(Color32::from_rgb(34, 53, 94))
                        .stroke(Stroke::new(1.0_f32, HERO_LINE))
                        .corner_radius(11)
                        .inner_margin(Margin::symmetric(17, 13))
                        .show(settings, |ui| self.run_settings(ui));
                });
            });

        ui.add_space(15.0);
        look::panel()
            .inner_margin(Margin::symmetric(23, 15))
            .show(ui, |ui| {
                if self.configured() {
                    if setup_row(ui, "机器人凭据", "已配置", "打开连接设置") {
                        self.set_page(Page::Connection);
                    }
                    ui.separator();
                }
                let sources = if self.settings.sources.is_empty() {
                    "可选，尚未添加资料".to_owned()
                } else {
                    format!("已声明 {} 项只读资料", self.settings.sources.len())
                };
                if setup_row(ui, "助手指令", &sources, "编辑指令") {
                    self.set_page(Page::Instructions);
                }
            });
        if let Some(command) = &self.pairing {
            ui.add_space(10.0);
            look::panel()
                .inner_margin(Margin::symmetric(23, 15))
                .show(ui, |ui| {
                    if setup_row(
                        ui,
                        "企微账号绑定",
                        "向机器人发送绑定指令，仅允许绑定账号使用。",
                        "复制指令",
                    ) {
                        ui.ctx().copy_text(command.clone());
                    }
                    ui.monospace(command);
                });
        }
        if matches!(
            self.update_check,
            UpdateCheck::Finished(Err(_)) | UpdateCheck::Finished(Ok(updates::Check::Downloaded(_)))
        ) {
            ui.add_space(9.0);
            self.update_bar(ui);
        }
    }

    fn connection_status(&mut self, ui: &mut Ui) {
        let color = match self.phase {
            Phase::Connected => Color32::from_rgb(137, 232, 184),
            Phase::Stopped => HERO_TEXT,
            Phase::Error => Color32::from_rgb(255, 192, 184),
            _ => Color32::from_rgb(177, 204, 255),
        };
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(9.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.0, color);
            ui.label(look::heading(self.phase.title(), 28.0).color(PAPER));
        });
        let hint = match self.phase {
            Phase::Stopped if !self.configured() => "填写机器人凭据后即可启动。",
            Phase::Stopped => "启动后，可在企微私聊里提问。",
            Phase::Waiting => "Codex 就绪后，服务会继续启动。",
            Phase::Starting => "正在检查本机 Codex。",
            Phase::Connecting => "正在认证企业微信机器人。",
            Phase::Connected if self.bound => "账号已绑定，助手可以接收私聊。",
            Phase::Connected => "请完成下方的账号绑定。",
            Phase::Reconnecting => "连接中断，正在重试。",
            Phase::Stopping => "正在关闭企微连接。",
            Phase::Error => &self.detail,
        };
        ui.label(RichText::new(hint).size(13.0).color(HERO_TEXT));
        ui.add_space(4.0);
        if self.control.is_some() || self.pending_start {
            ui.add_enabled_ui(self.phase != Phase::Stopping, |ui| {
                if look::hero_button(ui, "停止服务").clicked() {
                    self.stop();
                }
            });
        } else if self.configured() {
            if look::hero_button(ui, "启动服务").clicked() {
                if let Err(error) = self.start() {
                    self.phase = Phase::Error;
                    self.detail = format!("{error:#}");
                }
            }
        } else if look::hero_button(ui, "配置连接").clicked() {
            self.set_page(Page::Connection);
        }
    }

    fn run_settings(&self, ui: &mut Ui) {
        ui.label(look::heading("运行设置", 15.0).color(PAPER));
        ui.add_space(4.0);
        let model = if self.settings.codex_model.is_empty() {
            "使用 Codex 默认模型"
        } else {
            &self.settings.codex_model
        };
        setting_value(ui, "模型", model);
        setting_value(ui, "思考强度", effort_name(&self.settings.reasoning_effort));
        setting_value(
            ui,
            "开机自启",
            if self.settings.autostart {
                "已开启"
            } else {
                "已关闭"
            },
        );
    }

    fn instructions_page(&mut self, ui: &mut Ui) {
        look::panel().show(ui, |ui| {
            ui.label(look::heading("指令内容", 16.0));
            ui.add_space(4.0);
            let editor = egui::TextEdit::multiline(&mut self.draft.instructions)
                .desired_width(ui.available_width() - 28.0)
                .desired_rows(10)
                .char_limit(12_000)
                .margin(Margin::same(14))
                .hint_text(look::hint(
                    "例如：用中文回答。引用本地资料时附上文件路径和行号。",
                ));
            self.dirty |= ui.add(editor).changed();
            ui.add_space(7.0);
            egui::CollapsingHeader::new("添加资料的写法").show(ui, |ui| {
                ui.label(look::hint(
                    "每项资料单独写一行。目录和 Issue 仓库可以使用同一个名称。",
                ));
                ui.monospace(r"目录 工作文档 = D:\docs");
                ui.monospace("GitHub 反馈 = owner/repo");
                ui.monospace("GitLab 内部反馈 = https://gitlab.example.com | group/project");
            });
        });
    }

    fn connection_page(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.spacing_mut().item_spacing.y = 6.0;
        let card = look::panel().inner_margin(Margin::symmetric(23, 16));
        card.show(ui, |ui| {
            ui.label(look::heading("企业微信", 17.0));
            ui.add_space(5.0);
            ui.columns(2, |cols| {
                self.dirty |= look::field(
                    &mut cols[0],
                    "Bot ID",
                    &mut self.draft.bot_id,
                    "输入机器人 ID",
                    false,
                );
                self.dirty |= look::field(
                    &mut cols[1],
                    "Bot Secret",
                    &mut self.draft.bot_secret,
                    if self.settings.bot_secret.is_some() {
                        "已保存，留空可保留"
                    } else {
                        "输入机器人密钥"
                    },
                    true,
                );
            });
        });

        ui.add_space(9.0);
        card.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(look::heading("本机 Codex", 17.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.model_events.is_some() {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(look::hint("正在读取模型"));
                            ui.add(egui::Spinner::new().size(14.0).color(look::BLUE));
                        });
                    } else if look::link(
                        ui,
                        if self.models.is_empty() {
                            "读取本机模型"
                        } else {
                            "刷新模型列表"
                        },
                    )
                    .clicked()
                    {
                        if let Err(error) = self.fetch_models(ctx) {
                            self.notify(format!("{error:#}"), true);
                        }
                    }
                });
            });
            ui.add_space(5.0);
            ui.columns(2, |cols| {
                self.model_picker(&mut cols[0]);
                self.effort_picker(&mut cols[1]);
            });
            ui.add_space(3.0);
            egui::CollapsingHeader::new("高级连接选项").show(ui, |ui| {
                self.dirty |= look::field(
                    ui,
                    "Codex 程序",
                    &mut self.draft.codex_exe,
                    "留空自动查找",
                    false,
                );
                if look::link(ui, "浏览文件").clicked() {
                    match choose_program() {
                        Ok(Some(path)) => {
                            self.draft.codex_exe = path.display().to_string();
                            self.dirty = true;
                        }
                        Ok(None) => {}
                        Err(error) => self.notify(format!("{error:#}"), true),
                    }
                }
                ui.columns(2, |cols| {
                    self.dirty |= look::field(
                        &mut cols[0],
                        "配置目录",
                        &mut self.draft.codex_home,
                        "留空使用本机配置",
                        false,
                    );
                    self.dirty |= look::field(
                        &mut cols[1],
                        "模型通道",
                        &mut self.draft.model_provider,
                        "留空沿用 Codex",
                        false,
                    );
                });
                let old_model = self.draft.model.clone();
                if look::field(
                    ui,
                    "手动指定模型名",
                    &mut self.draft.model,
                    "留空使用默认模型",
                    false,
                ) {
                    let new_model = std::mem::replace(&mut self.draft.model, old_model);
                    self.select_model(new_model);
                }
            });
        });

        ui.add_space(9.0);
        look::panel()
            .inner_margin(Margin::symmetric(23, 15))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(look::heading("开机自启", 15.0));
                        ui.label(look::hint(
                            "登录 Windows 后驻留托盘，Codex 就绪时启动服务。",
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let text = if self.draft.autostart {
                            "已开启"
                        } else {
                            "已关闭"
                        };
                        self.dirty |= ui.checkbox(&mut self.draft.autostart, text).changed();
                    });
                });
                ui.separator();
                self.update_bar(ui);
            });
    }

    fn model_picker(&mut self, ui: &mut Ui) {
        ui.label(look::heading("模型", 14.0));
        let label = if self.draft.model.is_empty() {
            "使用 Codex 默认模型"
        } else {
            self.selected_model()
                .map_or(self.draft.model.as_str(), |model| model.name.as_str())
        }
        .to_owned();
        let mut selected = None;
        // egui remembers the popup height, so remeasure when the model count changes.
        ComboBox::from_id_salt(("codex_model", self.models.len()))
            .width(ui.available_width())
            .height(280.0)
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.spacing_mut().interact_size.y = 34.0;
                ui.spacing_mut().item_spacing.y = 4.0;
                if ui
                    .selectable_label(self.draft.model.is_empty(), "使用 Codex 默认模型")
                    .clicked()
                {
                    selected = Some(String::new());
                }
                for model in &self.models {
                    if ui
                        .selectable_label(self.draft.model == model.id, &model.name)
                        .clicked()
                    {
                        selected = Some(model.id.clone());
                    }
                }
                if self.models.is_empty() {
                    ui.label(look::hint("点击右上角读取本机模型"));
                }
            });
        if let Some(id) = selected {
            self.select_model(id);
        }
    }

    fn effort_picker(&mut self, ui: &mut Ui) {
        ui.label(look::heading("思考强度", 14.0));
        let model = self.selected_model();
        let efforts = model.map(|model| model.efforts.clone()).unwrap_or_else(|| {
            ["low", "medium", "high", "xhigh"]
                .iter()
                .map(|level| (*level).to_owned())
                .collect()
        });
        let default = model
            .and_then(|model| model.default_effort.as_deref())
            .map(|level| format!("跟随模型默认（{}）", effort_name(level)))
            .unwrap_or_else(|| "跟随模型默认".to_owned());
        let label = if self.draft.effort.is_empty() {
            default.clone()
        } else {
            effort_name(&self.draft.effort).to_owned()
        };
        ComboBox::from_id_salt("reasoning_effort")
            .width(ui.available_width())
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.spacing_mut().interact_size.y = 30.0;
                ui.spacing_mut().item_spacing.y = 4.0;
                self.dirty |= ui
                    .selectable_value(&mut self.draft.effort, String::new(), default)
                    .changed();
                for effort in efforts {
                    self.dirty |= ui
                        .selectable_value(
                            &mut self.draft.effort,
                            effort.clone(),
                            effort_name(&effort),
                        )
                        .changed();
                }
            });
    }
}

fn setup_row(ui: &mut Ui, heading: &str, subtitle: &str, action: &str) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(look::heading(heading, 15.0));
            ui.label(look::hint(subtitle));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            clicked = look::link(ui, action).clicked();
        });
    });
    clicked
}

fn setting_value(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(57.0, 19.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(57.0);
                ui.label(RichText::new(label).size(13.0).color(HERO_TEXT));
            },
        );
        ui.add(egui::Label::new(RichText::new(value).size(14.0).color(PAPER)).truncate());
    });
}

fn effort_name(value: &str) -> &str {
    match value {
        "" => "跟随模型默认",
        "none" => "不启用",
        "minimal" => "最少",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "很高",
        "max" => "最高",
        "ultra" => "极高",
        "persistent" => "持续",
        other => other,
    }
}
