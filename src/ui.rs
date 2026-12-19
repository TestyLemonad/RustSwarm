use crate::state::{
    validate_host_port, AppSettings, AppState, BotRow, BotStatus, ChatMessage, Command,
    CombatMode, LogKind, LogLine, SwarmMode,
};
use eframe::egui::{self, Color32, RichText};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, RwLock};

const PRESET_VERSIONS: [&str; 9] = [
    "1.21.4", "1.21.1", "1.20.4", "1.20.1", "1.19.4", "1.18.2", "1.16.5", "1.12.2", "1.8.9",
];
const BASE: Color32 = Color32::from_rgb(11, 17, 32);
const PANEL: Color32 = Color32::from_rgb(15, 23, 42);
const CARD: Color32 = Color32::from_rgb(20, 31, 49);
const SURFACE: Color32 = Color32::from_rgb(28, 40, 60);
const BORDER: Color32 = Color32::from_rgb(39, 52, 74);
const TEXT: Color32 = Color32::from_rgb(226, 232, 240);
const MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const INDIGO: Color32 = Color32::from_rgb(99, 102, 241);
const INDIGO_LIGHT: Color32 = Color32::from_rgb(165, 180, 252);
const GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const RED: Color32 = Color32::from_rgb(239, 68, 68);
const AMBER: Color32 = Color32::from_rgb(245, 158, 11);
const CORNER: egui::CornerRadius = egui::CornerRadius::same(8);
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogFilter {
    All,
    Chat,
    System,
}

pub struct RustSwarmApp {
    state: Arc<RwLock<AppState>>,
    tx: mpsc::Sender<Command>,
    settings: AppSettings,
    snapshot: AppState,
    last_snapshot_update: Instant,
    target_input: String,
    chat_input: String,
    chat_bot: Option<String>,
    log_filter: LogFilter,
    notice: Option<(String, bool)>,
}

impl RustSwarmApp {
    pub fn new(
        creation_context: &eframe::CreationContext<'_>,
        state: Arc<RwLock<AppState>>,
        tx: mpsc::Sender<Command>,
        settings: AppSettings,
    ) -> Self {
        apply_theme(&creation_context.egui_ctx);
        let settings = settings.sanitized();
        if let Ok(mut app_state) = state.try_write() {
            app_state.repaint.attach(creation_context.egui_ctx.clone());
            app_state.mode = settings.mode;
            app_state.swarm_mode = settings.swarm_mode;
            app_state.cps = settings.cps;
        }
        let snapshot = state
            .try_read()
            .map(|app_state| app_state.clone())
            .unwrap_or_default();

        Self {
            state,
            tx,
            settings,
            snapshot,
            last_snapshot_update: Instant::now(),
            target_input: String::new(),
            chat_input: String::new(),
            chat_bot: None,
            log_filter: LogFilter::All,
            notice: None,
        }
    }

    fn dispatch(&mut self, command: Command) {
        match self.tx.try_send(command) {
            Ok(()) => {
                if let Ok(state) = self.state.try_read() {
                    state.request_repaint();
                }
                self.notice = None;
            }
            Err(error) => {
                self.notice = Some((format!("Не удалось передать команду: {error}"), true));
            }
        }
    }

    fn report(&mut self, message: String, is_error: bool) {
        if let Ok(mut state) = self.state.try_write() {
            state.log(
                message.clone(),
                if is_error {
                    LogKind::Error
                } else {
                    LogKind::System
                },
            );
        }
        self.notice = Some((message, is_error));
    }

    fn connect(&mut self) {
        self.settings = self.settings.clone().sanitized();
        if let Err(error) = validate_host_port(&self.settings.address) {
            self.report(format!("Неверный адрес сервера: {error}"), true);
            return;
        }
        if self.settings.version.trim().is_empty() {
            self.report("Укажите версию Minecraft.".into(), true);
            return;
        }
        if let Err(error) = self.settings.save() {
            self.report(error, true);
            return;
        }

        self.dispatch(Command::Connect {
            address: self.settings.address.clone(),
            version: self.settings.version.clone(),
            count: self.settings.bot_count,
            join_delay_ms: self.settings.join_delay_ms,
        });
    }

    fn select_mode(&mut self, mode: CombatMode) {
        if self.settings.mode != mode {
            self.settings.mode = mode;
            self.dispatch(Command::Mode(mode));
        }
    }

    fn select_swarm_mode(&mut self, mode: SwarmMode) {
        if self.settings.swarm_mode != mode {
            self.settings.swarm_mode = mode;
            self.dispatch(Command::SwarmMode(mode));
        }
    }

    fn set_cps(&mut self, cps: u8) {
        self.settings.cps = cps.clamp(6, 16);
        self.dispatch(Command::Cps(self.settings.cps));
    }

    fn send_chat(&mut self) {
        let text = self.chat_input.trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.dispatch(Command::Chat(ChatMessage {
            text,
            bot: self.chat_bot.clone(),
        }));
        self.chat_input.clear();
    }

    fn draw_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("⚡ RUSTSWARM")
                        .size(20.0)
                        .strong()
                        .color(INDIGO_LIGHT),
                );
                let (label, color) = if self.snapshot.swarm_active {
                    ("РОЙ АКТИВЕН", GREEN)
                } else {
                    ("ОТКЛЮЧЕН", MUTED)
                };
                ui.label(RichText::new(label).size(10.5).strong().color(color));
            });
            ui.add_space(4.0);
            ui.separator();

            ui.vertical(|ui| {
                field_label(ui, "Сервер");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.address)
                        .desired_width(190.0)
                        .hint_text("localhost:25565"),
                );
            });

            ui.vertical(|ui| {
                field_label(ui, "Версия Minecraft");
                ui.horizontal(|ui| {
                    let selected = if PRESET_VERSIONS.contains(&self.settings.version.as_str()) {
                        self.settings.version.clone()
                    } else {
                        "Своя".to_owned()
                    };
                    egui::ComboBox::from_id_salt("minecraft-version-presets")
                        .selected_text(selected)
                        .width(88.0)
                        .show_ui(ui, |ui| {
                            for version in PRESET_VERSIONS {
                                if ui
                                    .selectable_label(
                                        self.settings.version.as_str() == version,
                                        version,
                                    )
                                    .clicked()
                                {
                                    self.settings.version = version.to_owned();
                                }
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.version)
                            .desired_width(82.0)
                            .hint_text("Своя"),
                    );
                });
            });

            ui.vertical(|ui| {
                field_label(ui, "Кол-во ботов");
                ui.add(
                    egui::DragValue::new(&mut self.settings.bot_count)
                        .range(1..=50)
                        .suffix(" ботов"),
                );
            });

            ui.vertical(|ui| {
                field_label(ui, "Задержка входа");
                ui.add(
                    egui::DragValue::new(&mut self.settings.join_delay_ms)
                        .range(0..=60_000)
                        .speed(100.0)
                        .suffix(" мс"),
                );
            });

            let (button_text, button_color) = if self.snapshot.swarm_active {
                ("Отключить", RED)
            } else {
                ("Подключить рой", GREEN)
            };
            let clicked = ui
                .add_sized(
                    [190.0, 48.0],
                    egui::Button::new(
                        RichText::new(button_text)
                            .size(15.0)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(button_color)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(CORNER),
                )
                .clicked();
            if clicked {
                if self.snapshot.swarm_active {
                    self.dispatch(Command::Disconnect);
                } else {
                    self.connect();
                }
            }
        });

        if let Some((notice, is_error)) = &self.notice {
            ui.add_space(4.0);
            ui.label(
                RichText::new(notice)
                    .size(11.5)
                    .color(if *is_error { RED } else { MUTED }),
            );
        }
    }

    fn draw_left(&self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("МОНИТОРИНГ РОЯ")
                .size(12.0)
                .strong()
                .color(MUTED),
        );
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Боты онлайн: {} / {}",
                    self.snapshot.online_count(),
                    self.snapshot.bots.len()
                ))
                .size(16.0)
                .strong()
                .color(TEXT),
            );
        });
        ui.add_space(8.0);
        ui.separator();

        if self.snapshot.bots.is_empty() {
            egui::Frame::new()
                .fill(CARD)
                .stroke(egui::Stroke::new(1.0_f32, BORDER))
                .corner_radius(CORNER)
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Список ботов появится после подключения роя.")
                            .color(MUTED),
                    );
                });
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for bot in &self.snapshot.bots {
                    bot_card(ui, bot);
                    ui.add_space(8.0);
                }
            });
    }

    fn draw_right(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(
                    RichText::new("РЕЖИМ РОЯ")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                ui.add_space(4.0);
                let mut selected_swarm_mode = None;
                for mode in [SwarmMode::Attack, SwarmMode::Wait, SwarmMode::SearchGear] {
                    if ui
                        .selectable_label(self.settings.swarm_mode == mode, mode.label())
                        .clicked()
                    {
                        selected_swarm_mode = Some(mode);
                    }
                }
                if let Some(mode) = selected_swarm_mode {
                    self.select_swarm_mode(mode);
                }
                ui.label(
                    RichText::new(self.settings.swarm_mode.description())
                        .size(10.5)
                        .color(MUTED),
                );
                ui.add_space(10.0);
                ui.separator();
                ui.label(
                    RichText::new("ЦЕЛЬ · PvP / СЛЕДОВАНИЕ")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.target_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("Ник игрока"),
                );
                ui.add_space(6.0);

                let mut choose_target = false;
                ui.horizontal(|ui| {
                    let choose = ui.add_sized(
                        [ui.available_width() * 0.52, 36.0],
                        egui::Button::new("Выбрать цель")
                            .fill(INDIGO)
                            .stroke(egui::Stroke::NONE)
                            .corner_radius(CORNER),
                    );
                    choose_target = choose.clicked();
                    let stop = ui.add_sized(
                        [ui.available_width(), 36.0],
                        egui::Button::new(
                            RichText::new("СТОП · Сбросить")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(RED)
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(CORNER),
                    );
                    if stop.clicked() {
                        self.dispatch(Command::Stop);
                    }
                });
                if choose_target {
                    let nickname = self.target_input.trim().to_owned();
                    if nickname.is_empty() {
                        self.report("Введите ник цели.".into(), true);
                    } else {
                        self.dispatch(Command::Attack { nickname });
                    }
                }

                ui.add_space(10.0);
                ui.label(RichText::new("ИГРОКИ В ЗОНЕ ВИДИМОСТИ").size(10.5).strong().color(MUTED));
                ui.add_space(4.0);
                let players = self.snapshot.players.clone();
                if players.is_empty() {
                    ui.label(RichText::new("Пока никого не видно").size(11.5).color(MUTED));
                } else {
                    egui::ScrollArea::vertical()
                        .max_height(126.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for nickname in players {
                                let selected = self.snapshot.target.as_deref() == Some(nickname.as_str());
                                if ui
                                    .selectable_label(
                                        selected,
                                        RichText::new(format!("●  {nickname}"))
                                            .color(if selected { INDIGO_LIGHT } else { TEXT }),
                                    )
                                    .clicked()
                                {
                                    self.target_input = nickname.clone();
                                    self.dispatch(Command::Attack { nickname });
                                }
                            }
                        });
                }

                ui.add_space(12.0);
                ui.separator();
                ui.label(
                    RichText::new("НАСТРОЙКИ РЕЖИМА БОЯ")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                ui.add_space(4.0);
                let mut selected_mode = None;
                if ui
                    .selectable_label(
                        self.settings.mode == CombatMode::Cooldown,
                        "Режим 1.9+ · По кулдауну",
                    )
                    .clicked()
                {
                    selected_mode = Some(CombatMode::Cooldown);
                }
                if ui
                    .selectable_label(
                        self.settings.mode == CombatMode::ClickSpam,
                        "Режим 1.8 · Спам кликами",
                    )
                    .clicked()
                {
                    selected_mode = Some(CombatMode::ClickSpam);
                }
                if let Some(mode) = selected_mode {
                    self.select_mode(mode);
                }
                if self.settings.mode == CombatMode::ClickSpam {
                    let response = ui.add(
                        egui::Slider::new(&mut self.settings.cps, 6..=16)
                            .text("CPS")
                            .show_value(true),
                    );
                    if response.changed() {
                        let cps = self.settings.cps;
                        self.set_cps(cps);
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.label(
                    RichText::new("БЫСТРЫЕ ДЕЙСТВИЯ")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                ui.add_space(6.0);
                if ui
                    .add_sized(
                        [ui.available_width(), 34.0],
                        egui::Button::new("Прыгнуть всем")
                            .fill(SURFACE)
                            .corner_radius(CORNER),
                    )
                    .clicked()
                {
                    self.dispatch(Command::JumpAll);
                }
                ui.add_space(5.0);
                let sneak_label = if self.snapshot.sneaking {
                    "Встать · Shift"
                } else {
                    "Присесть · Shift"
                };
                if ui
                    .add_sized(
                        [ui.available_width(), 34.0],
                        egui::Button::new(sneak_label)
                            .fill(SURFACE)
                            .corner_radius(CORNER),
                    )
                    .clicked()
                {
                    self.dispatch(Command::ToggleSneak);
                }
            });
    }

    fn draw_center(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("ЧАТ И СОБЫТИЯ")
                    .size(12.0)
                    .strong()
                    .color(MUTED),
            );
            ui.add_space(8.0);
            for (filter, label) in [
                (LogFilter::All, "Все"),
                (LogFilter::Chat, "Игровой чат"),
                (LogFilter::System, "Системные логи"),
            ] {
                if ui
                    .selectable_label(self.log_filter == filter, label)
                    .clicked()
                {
                    self.log_filter = filter;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("Работа {} с", self.snapshot.started.elapsed().as_secs()))
                        .size(10.5)
                        .color(MUTED),
                );
            });
        });
        ui.separator();

        let log_height = (ui.available_height() - 62.0).max(140.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .max_height(log_height)
            .show(ui, |ui| {
                for line in self.snapshot.logs.iter().filter(|line| self.show_log(line)) {
                    log_line(ui, line);
                    ui.add_space(4.0);
                }
            });

        ui.separator();
        let mut submit = false;
        ui.horizontal(|ui| {
            let remaining_width = ui.available_width();
            let message_width = (remaining_width - 275.0).max(120.0);
            let response = ui.add_sized(
                [message_width, 38.0],
                egui::TextEdit::singleline(&mut self.chat_input)
                    .hint_text("Напишите сообщение в игровой чат…"),
            );
            let enter_pressed = response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));

            let selected_sender = self
                .chat_bot
                .clone()
                .unwrap_or_else(|| "Все боты".to_owned());
            egui::ComboBox::from_id_salt("chat-sender")
                .selected_text(selected_sender)
                .width(118.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.chat_bot, None, "Все боты");
                    for bot in &self.snapshot.bots {
                        ui.selectable_value(
                            &mut self.chat_bot,
                            Some(bot.name.clone()),
                            bot.name.as_str(),
                        );
                    }
                });
            let clicked = ui
                .add_sized(
                    [145.0, 38.0],
                    egui::Button::new("Отправить в чат")
                        .fill(INDIGO)
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(CORNER),
                )
                .clicked();
            submit = clicked || enter_pressed;
        });
        if submit {
            self.send_chat();
        }
    }

    fn show_log(&self, line: &LogLine) -> bool {
        match self.log_filter {
            LogFilter::All => true,
            LogFilter::Chat => line.kind == LogKind::Chat,
            LogFilter::System => line.kind != LogKind::Chat,
        }
    }
}

impl eframe::App for RustSwarmApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if self.last_snapshot_update.elapsed() >= SNAPSHOT_INTERVAL {
            if let Ok(state) = self.state.try_read() {
                self.snapshot = state.clone();
                self.last_snapshot_update = Instant::now();
            }
        }

        egui::TopBottomPanel::top("connection-controls")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER))
                    .inner_margin(egui::Margin::symmetric(14, 9)),
            )
            .show(context, |ui| self.draw_top(ui));

        egui::SidePanel::left("swarm-monitor")
            .default_width(286.0)
            .min_width(250.0)
            .max_width(370.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(context, |ui| self.draw_left(ui));

        egui::SidePanel::right("swarm-actions")
            .default_width(278.0)
            .min_width(250.0)
            .max_width(340.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(context, |ui| self.draw_right(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BASE)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(context, |ui| self.draw_center(ui));

        context.request_repaint_after(Duration::from_millis(33));
    }
}

fn apply_theme(context: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BASE;
    visuals.window_fill = PANEL;
    visuals.window_corner_radius = CORNER;
    visuals.override_text_color = Some(TEXT);
    visuals.faint_bg_color = CARD;
    visuals.extreme_bg_color = Color32::from_rgb(8, 13, 25);
    visuals.selection.bg_fill = INDIGO;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, INDIGO_LIGHT);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.corner_radius = CORNER;
    visuals.widgets.inactive.bg_fill = SURFACE;
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.corner_radius = CORNER;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(47, 61, 88);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CORNER;
    visuals.widgets.active.bg_fill = INDIGO;
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CORNER;
    visuals.widgets.open.bg_fill = SURFACE;
    visuals.widgets.open.corner_radius = CORNER;
    context.set_visuals(visuals);

    let mut style = (*context.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.window_margin = egui::Margin::same(12);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size = egui::vec2(40.0, 32.0);
    style.spacing.slider_width = 150.0;
    context.set_style(style);
}

fn field_label(ui: &mut egui::Ui, label: &str) {
    ui.label(RichText::new(label).size(10.5).color(MUTED));
}

fn bot_card(ui: &mut egui::Ui, bot: &BotRow) {
    let status_color = match bot.status {
        BotStatus::Online => GREEN,
        BotStatus::Connecting => AMBER,
        BotStatus::Dead | BotStatus::Offline => RED,
    };
    let health = bot.hp.clamp(0.0, 20.0);
    let coords = bot.coords.map_or_else(
        || "X —  Y —  Z —".to_owned(),
        |[x, y, z]| format!("X {x:.1}  Y {y:.1}  Z {z:.1}"),
    );

    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(CORNER)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").size(13.0).color(status_color));
                ui.label(RichText::new(&bot.name).strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(bot.status.label()).size(10.5).color(status_color));
                });
            });
            ui.add_space(5.0);
            ui.add(
                egui::ProgressBar::new(health / 20.0)
                    .desired_height(14.0)
                    .fill(if health > 10.0 { GREEN } else { AMBER })
                    .corner_radius(egui::CornerRadius::same(6))
                    .text(format!("{health:.0}/20 ЗД")),
            );
            ui.add_space(3.0);
            ui.label(RichText::new(bot.action.label()).size(11.0).color(INDIGO_LIGHT));
            ui.label(RichText::new(coords).size(10.5).color(MUTED));
        });
}

fn log_line(ui: &mut egui::Ui, line: &LogLine) {
    match line.kind {
        LogKind::Chat => {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("MC  ·").size(11.5).strong().color(INDIGO_LIGHT));
                if let Some((nickname, message)) = split_chat_nickname(&line.text) {
                    ui.label(RichText::new(nickname).strong().color(INDIGO_LIGHT));
                    ui.label(RichText::new(": ").color(MUTED));
                    ui.label(RichText::new(message).color(TEXT));
                } else {
                    ui.label(RichText::new(&line.text).color(TEXT));
                }
            });
        }
        LogKind::System => {
            ui.label(RichText::new(&line.text).size(12.0).color(INDIGO_LIGHT));
        }
        LogKind::Error => {
            ui.label(RichText::new(&line.text).size(12.0).color(RED));
        }
    }
}

fn split_chat_nickname(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix("[MC] ").unwrap_or(text);
    let (nickname, message) = text.split_once(':')?;
    if nickname.is_empty()
        || nickname.len() > 32
        || nickname.chars().any(char::is_whitespace)
        || message.trim().is_empty()
    {
        return None;
    }
    Some((nickname, message.trim()))
}
