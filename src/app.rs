//! Native egui interface: agent sidebar, chat with live streaming, composer,
//! agent editor and settings.

use crate::detect::{self, Detected};
use crate::i18n::{Lang, t};
use crate::providers::{self, Kind, PROVIDERS};
use crate::runtime::Runtime;
use crate::store::{Agent, Message, QueueItem, Store, new_id, now_ms};
use eframe::egui::{self, Color32, RichText};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MESSAGE_WINDOW: usize = 300;

struct Editor {
    agent: Agent,
    is_new: bool,
}

pub struct App {
    rt: Arc<Runtime>,
    store: Arc<Store>,
    agents: Vec<Agent>,
    counts: HashMap<String, usize>,
    selected: Option<String>,
    messages: Vec<Message>,
    queue: Vec<QueueItem>,
    loaded_version: u64,
    loaded_for: Option<String>,
    composer: String,
    editor: Option<Editor>,
    show_settings: bool,
    confirm_delete: Option<String>,
    detected: detect::Shared,
    md: CommonMarkCache,
    lang: Lang,
    dark: bool,
    bench: Option<Instant>,
    frames: u32,
    shot: Option<Shot>,
}

/// `--screenshot PATH [--view settings|editor]`: renders, saves a PNG, exits.
pub struct Shot {
    pub path: std::path::PathBuf,
    pub view: String,
    pub requested: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, store: Arc<Store>, bench: Option<Instant>, shot: Option<Shot>) -> App {
        let ctx = cc.egui_ctx.clone();
        let repaint_ctx = ctx.clone();
        let rt = Runtime::start(store.clone(), Arc::new(move || repaint_ctx.request_repaint()));
        let detect_ctx = ctx.clone();
        let detected = detect::spawn(move || detect_ctx.request_repaint());
        let lang = Lang::from_code(&store.setting("lang").unwrap_or_default());
        let dark = store.setting("theme").as_deref() != Some("light");
        ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        ctx.global_style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(8.0, 4.0);
        });
        let selected = store.setting("selected");
        App {
            rt,
            store,
            agents: Vec::new(),
            counts: HashMap::new(),
            selected,
            messages: Vec::new(),
            queue: Vec::new(),
            loaded_version: 0,
            loaded_for: None,
            composer: String::new(),
            editor: None,
            show_settings: false,
            confirm_delete: None,
            detected,
            md: CommonMarkCache::default(),
            lang,
            dark,
            bench,
            frames: 0,
            shot,
        }
    }

    fn tr(&self, key: &str) -> &'static str {
        t(self.lang, key)
    }

    fn reload(&mut self) {
        let v = self.rt.version();
        if v == self.loaded_version && self.loaded_for == self.selected {
            return;
        }
        self.loaded_version = v;
        self.loaded_for = self.selected.clone();
        self.agents = self.store.agents();
        self.counts = self.store.pending_counts();
        if let Some(id) = &self.selected {
            if !self.agents.iter().any(|a| &a.id == id) {
                self.selected = self.agents.first().map(|a| a.id.clone());
            }
        } else {
            self.selected = self.agents.first().map(|a| a.id.clone());
        }
        match &self.selected {
            Some(id) => {
                self.messages = self.store.messages(id, MESSAGE_WINDOW);
                self.queue = self.store.queue(id);
            }
            None => {
                self.messages.clear();
                self.queue.clear();
            }
        }
    }

    fn select(&mut self, id: String) {
        self.store.set_setting("selected", &id);
        self.selected = Some(id);
        self.composer.clear();
    }

    fn detected(&self) -> Option<Vec<Detected>> {
        self.detected.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn new_agent(&self) -> Agent {
        let id = new_id();
        // Prefer the first installed CLI provider.
        let provider = self
            .detected()
            .and_then(|d| d.into_iter().find(|x| x.available && x.path.is_some()).map(|x| x.id))
            .unwrap_or("claude");
        Agent {
            name: format!("Agente {}", self.agents.len() + 1),
            provider: provider.into(),
            workspace: crate::paths::agent_workspace(&id).to_string_lossy().into_owned(),
            id,
            created_at: now_ms(),
            ..Default::default()
        }
    }
}

fn avatar_color(id: &str) -> Color32 {
    let h = id.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    let palette = [
        Color32::from_rgb(0xE0, 0x6C, 0x4F),
        Color32::from_rgb(0x4F, 0x9D, 0xE0),
        Color32::from_rgb(0x6C, 0xC2, 0x7A),
        Color32::from_rgb(0xC2, 0x7A, 0xD6),
        Color32::from_rgb(0xE0, 0xB0, 0x4F),
        Color32::from_rgb(0x4F, 0xC9, 0xC2),
    ];
    palette[(h as usize) % palette.len()]
}

fn avatar(ui: &mut egui::Ui, agent: &Agent, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), size / 2.0, avatar_color(&agent.id));
    let initial = agent.name.chars().next().unwrap_or('?').to_uppercase().to_string();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        egui::FontId::proportional(size * 0.5),
        Color32::WHITE,
    );
}

pub fn open_path(path: &str) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { format!("{s}s") } else { format!("{}m{:02}s", s / 60, s % 60) }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.reload();
        self.frames += 1;
        if let Some(start) = self.bench {
            if self.frames == 2 {
                println!("first_frame_ms={}", start.elapsed().as_millis());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }

        self.screenshot(&ctx);
        self.sidebar(ui);
        self.windows(&ctx);
        egui::CentralPanel::default().show(ui, |ui| self.chat(ui));

        if !self.rt.running().is_empty() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

impl App {
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        if self.frames == 3 {
            match shot.view.as_str() {
                "settings" => self.show_settings = true,
                "editor" => {
                    let agent = self.selected.as_ref().and_then(|id| self.agents.iter().find(|a| &a.id == id)).cloned();
                    self.editor = Some(match agent {
                        Some(a) => Editor { agent: a, is_new: false },
                        None => Editor { agent: self.new_agent(), is_new: true },
                    });
                }
                _ => {}
            }
        }
        // Give detection and layout a moment to settle.
        if self.frames == 90 && !shot.requested {
            shot.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = image {
            let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            let png = crate::png::encode_rgba(img.size[0] as u32, img.size[1] as u32, &rgba);
            let _ = std::fs::write(&shot.path, png);
            println!("screenshot={}", shot.path.display());
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("agents")
            .resizable(true)
            .default_size(230.0)
            .min_size(180.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("🦀 OpenRust").size(18.0).strong());
                });
                ui.add_space(4.0);
                if ui
                    .add_sized([ui.available_width(), 28.0], egui::Button::new(self.tr("new_agent")))
                    .clicked()
                {
                    self.editor = Some(Editor { agent: self.new_agent(), is_new: true });
                }
                ui.add_space(6.0);
                ui.label(RichText::new(self.tr("agents")).small().weak());
                let running = self.rt.running();
                let mut clicked: Option<String> = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(ui.available_height() - 36.0)
                    .show(ui, |ui| {
                        if self.agents.is_empty() {
                            ui.label(RichText::new(self.tr("no_agents")).weak());
                        }
                        for a in &self.agents {
                            let selected = self.selected.as_deref() == Some(a.id.as_str());
                            let queued = self.counts.get(&a.id).copied().unwrap_or(0);
                            let busy = running.contains(&a.id);
                            let resp = egui::Frame::new()
                                .fill(if selected { ui.visuals().selection.bg_fill.gamma_multiply(0.35) } else { Color32::TRANSPARENT })
                                .corner_radius(6.0)
                                .inner_margin(egui::Margin::symmetric(6, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        avatar(ui, a, 26.0);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(&a.name).strong());
                                            let mut sub = providers::label(&a.provider).to_string();
                                            if a.paused {
                                                sub.push_str(&format!(" · {}", t(self.lang, "paused")));
                                            }
                                            if queued > 0 {
                                                sub.push_str(&format!(" · {queued} {}", t(self.lang, "queued")));
                                            }
                                            ui.label(RichText::new(sub).small().weak());
                                        });
                                        if busy {
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.spinner();
                                            });
                                        }
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                clicked = Some(a.id.clone());
                            }
                        }
                    });
                if let Some(id) = clicked {
                    self.select(id);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(4.0);
                    if ui.button(self.tr("settings")).clicked() {
                        self.show_settings = !self.show_settings;
                    }
                });
            });
    }

    fn chat(&mut self, ui: &mut egui::Ui) {
        let Some(agent) = self.selected.as_ref().and_then(|id| self.agents.iter().find(|a| &a.id == id)).cloned() else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(if self.agents.is_empty() { self.tr("no_agents") } else { self.tr("pick_agent") }).weak());
            });
            return;
        };
        let live = self.rt.live(&agent.id);

        // Header
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            avatar(ui, &agent, 30.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(&agent.name).size(16.0).strong());
                let model = if agent.model.trim().is_empty() { t(self.lang, "model_hint").to_string() } else { agent.model.clone() };
                ui.label(RichText::new(format!("{} · {}", providers::label(&agent.provider), model)).small().weak());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("⋯", |ui| {
                    if ui.button(self.tr("new_session")).clicked() {
                        self.store.set_session(&agent.id, None);
                        self.store.add_message(&agent.id, "system", "", "— nova sessão —");
                        self.rt.changed();
                        ui.close();
                    }
                    if ui.button(self.tr("clear_chat")).clicked() {
                        self.store.clear_messages(&agent.id);
                        self.rt.changed();
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(RichText::new(self.tr("delete")).color(Color32::from_rgb(0xE0, 0x55, 0x55))).clicked() {
                        self.confirm_delete = Some(agent.id.clone());
                        ui.close();
                    }
                });
                if ui.button(self.tr("folder")).clicked() {
                    open_path(&agent.workspace);
                }
                if ui.button(self.tr("edit")).clicked() {
                    self.editor = Some(Editor { agent: agent.clone(), is_new: false });
                }
                let pause_label = if agent.paused { self.tr("resume") } else { self.tr("pause") };
                if ui.button(pause_label).clicked() {
                    self.store.set_paused(&agent.id, !agent.paused);
                    self.rt.changed();
                    self.rt.notify();
                }
                if live.is_some() && ui.button(self.tr("stop")).clicked() {
                    self.rt.cancel(&agent.id);
                }
            });
        });
        ui.separator();

        // Composer at the bottom
        egui::Panel::bottom("composer")
            .resizable(false)
            .show_separator_line(false)
            .show(ui, |ui| self.composer(ui, &agent));

        // Messages
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(900.0));
                if self.messages.is_empty() && live.is_none() {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| ui.label(RichText::new(self.tr("empty_chat")).weak()));
                }
                let msgs = std::mem::take(&mut self.messages);
                for m in &msgs {
                    self.message(ui, &agent, m);
                }
                self.messages = msgs;
                if let Some(l) = &live {
                    self.live_turn(ui, &agent, l);
                }
                ui.add_space(8.0);
            });
    }

    fn message(&mut self, ui: &mut egui::Ui, agent: &Agent, m: &Message) {
        let weak = ui.visuals().weak_text_color();
        match m.role.as_str() {
            "user" | "agent" => {
                let title = if m.role == "agent" { format!("✉ {} {}", self.tr("from"), m.author) } else { self.tr("you").to_string() };
                egui::Frame::new()
                    .fill(ui.visuals().faint_bg_color)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(title).small().strong());
                        CommonMarkViewer::new().show(ui, &mut self.md, &m.content);
                    });
                ui.add_space(4.0);
            }
            "assistant" => {
                ui.horizontal(|ui| {
                    avatar(ui, agent, 18.0);
                    ui.label(RichText::new(&agent.name).small().strong());
                });
                CommonMarkViewer::new().show(ui, &mut self.md, &m.content);
                ui.add_space(8.0);
            }
            "tool" => {
                let lines: Vec<&str> = m.content.lines().collect();
                if lines.len() <= 3 {
                    for l in lines {
                        ui.label(RichText::new(l).monospace().small().color(weak));
                    }
                } else {
                    egui::CollapsingHeader::new(RichText::new(format!("› {} {}", lines.len(), self.tr("actions"))).small().color(weak))
                        .id_salt(("tool", m.id))
                        .show(ui, |ui| {
                            for l in lines {
                                ui.label(RichText::new(l).monospace().small().color(weak));
                            }
                        });
                }
                ui.add_space(2.0);
            }
            "error" => {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(0xE0, 0x55, 0x55, 30))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("⚠ {}", m.content)).color(Color32::from_rgb(0xE0, 0x66, 0x66)));
                    });
                ui.add_space(4.0);
            }
            _ => {
                ui.vertical_centered(|ui| ui.label(RichText::new(&m.content).small().color(weak)));
            }
        }
    }

    fn live_turn(&mut self, ui: &mut egui::Ui, agent: &Agent, l: &crate::runtime::Live) {
        let weak = ui.visuals().weak_text_color();
        ui.horizontal(|ui| {
            avatar(ui, agent, 18.0);
            ui.label(RichText::new(&agent.name).small().strong());
            ui.spinner();
            ui.label(RichText::new(format!("{} · {}", self.tr("working"), elapsed(l.started.elapsed()))).small().color(weak));
        });
        let skip = l.tools.len().saturating_sub(6);
        for tl in &l.tools[skip..] {
            ui.label(RichText::new(format!("› {tl}")).monospace().small().color(weak));
        }
        if !l.thought.trim().is_empty() {
            egui::CollapsingHeader::new(RichText::new(self.tr("thinking")).small().color(weak))
                .id_salt("live-thought")
                .show(ui, |ui| {
                    let tail: String = {
                        let chars: Vec<char> = l.thought.chars().collect();
                        chars[chars.len().saturating_sub(2000)..].iter().collect()
                    };
                    ui.label(RichText::new(tail).small().italics().color(weak));
                });
        }
        if !l.text.is_empty() {
            CommonMarkViewer::new().show(ui, &mut self.md, &l.text);
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui, agent: &Agent) {
        ui.add_space(4.0);
        if !self.queue.is_empty() {
            let mut cancel: Option<i64> = None;
            egui::CollapsingHeader::new(RichText::new(format!("{} {}", self.queue.len(), self.tr("queued"))).small())
                .id_salt("queue")
                .show(ui, |ui| {
                    for q in &self.queue {
                        ui.horizontal(|ui| {
                            if ui.small_button("✕").on_hover_text(t(self.lang, "remove")).clicked() {
                                cancel = Some(q.id);
                            }
                            let who = if q.kind == "agent" { format!("✉ {}: ", q.author) } else { String::new() };
                            ui.label(RichText::new(format!("{who}{}", providers::short(&q.content, 90))).small());
                        });
                    }
                });
            if let Some(id) = cancel {
                self.store.cancel_item(id);
                self.rt.changed();
            }
        }
        let id = egui::Id::unique("composer-input");
        let focused = ui.ctx().memory(|m| m.has_focus(id));
        let mut send = false;
        if focused {
            send = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        }
        ui.horizontal(|ui| {
            let w = ui.available_width() - 80.0;
            ui.add(
                egui::TextEdit::multiline(&mut self.composer)
                    .id(id)
                    .hint_text(t(self.lang, "composer_hint"))
                    .desired_rows(2)
                    .desired_width(w),
            );
            if ui.add_sized([70.0, 40.0], egui::Button::new(t(self.lang, "send"))).clicked() {
                send = true;
            }
        });
        if send && !self.composer.trim().is_empty() {
            let text = std::mem::take(&mut self.composer);
            self.rt.send(&agent.id, text.trim());
            ui.ctx().memory_mut(|m| m.request_focus(id));
        }
        ui.add_space(6.0);
    }

    fn windows(&mut self, ctx: &egui::Context) {
        self.editor_window(ctx);
        self.settings_window(ctx);
        if let Some(id) = self.confirm_delete.clone() {
            let mut close = false;
            egui::Window::new(self.tr("delete"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(self.tr("confirm_delete"));
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(self.tr("delete")).color(Color32::from_rgb(0xE0, 0x55, 0x55))).clicked() {
                            self.rt.cancel(&id);
                            self.store.delete_agent(&id);
                            self.selected = None;
                            self.rt.changed();
                            close = true;
                        }
                        if ui.button(self.tr("cancel")).clicked() {
                            close = true;
                        }
                    });
                });
            if close {
                self.confirm_delete = None;
            }
        }
    }

    fn editor_window(&mut self, ctx: &egui::Context) {
        let Some(mut ed) = self.editor.take() else { return };
        let detected = self.detected();
        let lang = self.lang;
        let mut open = true;
        let mut done = false;
        let mut cancelled = false;
        let title = if ed.is_new { t(lang, "new_agent").trim_start_matches('＋').trim().to_string() } else { format!("{} — {}", t(lang, "edit").trim_start_matches('✏').trim(), ed.agent.name) };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let a = &mut ed.agent;
                egui::Grid::new("agent-form").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(t(lang, "name"));
                    ui.add(egui::TextEdit::singleline(&mut a.name).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(t(lang, "provider"));
                    let info = |id: &str| detected.as_ref().and_then(|d| d.iter().find(|x| x.id == id).cloned());
                    egui::ComboBox::from_id_salt("provider")
                        .selected_text(providers::label(&a.provider))
                        .width(320.0)
                        .show_ui(ui, |ui| {
                            for p in PROVIDERS {
                                let status = match info(p.id) {
                                    None => format!("  ({})", t(lang, "detecting")),
                                    Some(d) if !d.available => format!("  ({})", t(lang, "not_found")),
                                    Some(d) => d.version.map(|v| format!("  {v}")).unwrap_or_default(),
                                };
                                if ui.selectable_label(a.provider == p.id, format!("{}{status}", p.label)).clicked() {
                                    a.provider = p.id.to_string();
                                }
                            }
                        });
                    ui.end_row();

                    let def = providers::def(&a.provider);
                    if let Some(d) = info(def.id) {
                        if !d.available && !def.install_hint.is_empty() {
                            ui.label("");
                            ui.label(RichText::new(format!("{}: {}", t(lang, "not_found"), def.install_hint)).small().color(Color32::from_rgb(0xE0, 0xA0, 0x40)));
                            ui.end_row();
                        }
                    }

                    ui.label(t(lang, "model"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut a.model).hint_text(t(lang, "model_hint")).desired_width(240.0));
                        if let Some(d) = info(def.id) {
                            if !d.models.is_empty() {
                                egui::ComboBox::from_id_salt("models").selected_text(t(lang, "models")).show_ui(ui, |ui| {
                                    for m in &d.models {
                                        if ui.selectable_label(&a.model == m, m).clicked() {
                                            a.model = m.clone();
                                        }
                                    }
                                });
                            }
                        }
                    });
                    ui.end_row();

                    if def.kind == Kind::OpenAi {
                        ui.label(t(lang, "endpoint"));
                        ui.add(egui::TextEdit::singleline(&mut a.endpoint).hint_text(def.default_endpoint).desired_width(f32::INFINITY));
                        ui.end_row();
                        ui.label(t(lang, "api_key"));
                        ui.add(egui::TextEdit::singleline(&mut a.api_key).password(true).desired_width(f32::INFINITY));
                        ui.end_row();
                    }
                    if def.id == "acp" {
                        ui.label(t(lang, "command"));
                        ui.add(egui::TextEdit::singleline(&mut a.command).hint_text("npx -y my-agent --acp").desired_width(f32::INFINITY));
                        ui.end_row();
                    }

                    ui.label(t(lang, "workspace"));
                    ui.add(egui::TextEdit::singleline(&mut a.workspace).desired_width(f32::INFINITY));
                    ui.end_row();
                });
                ui.label(t(lang, "instructions"));
                ui.add(
                    egui::TextEdit::multiline(&mut a.instructions)
                        .hint_text(t(lang, "instructions_hint"))
                        .desired_rows(8)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let label = if ed.is_new { t(lang, "create") } else { t(lang, "save") };
                    let valid = !a.name.trim().is_empty() && !a.workspace.trim().is_empty();
                    if ui.add_enabled(valid, egui::Button::new(label)).clicked() {
                        a.name = a.name.trim().to_string();
                        done = true;
                    }
                    if ui.button(t(lang, "cancel")).clicked() {
                        cancelled = true;
                    }
                });
            });
        if cancelled {
            return;
        }
        if done {
            {
                let _ = std::fs::create_dir_all(&ed.agent.workspace);
                if ed.is_new {
                    let _ = self.store.insert_agent(&ed.agent);
                    self.select(ed.agent.id.clone());
                } else {
                    // Provider changes invalidate the provider session.
                    if let Some(old) = self.store.agent(&ed.agent.id) {
                        if old.provider != ed.agent.provider {
                            ed.agent.session_id = None;
                        } else {
                            ed.agent.session_id = old.session_id;
                        }
                        ed.agent.paused = old.paused;
                    }
                    let _ = self.store.update_agent(&ed.agent);
                }
                providers::write_instruction_files(&ed.agent);
                self.rt.changed();
            }
        } else if open {
            self.editor = Some(ed);
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        let detected = self.detected();
        egui::Window::new(self.tr("settings").trim_start_matches('⚙').trim())
            .open(&mut open)
            .collapsible(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                egui::Grid::new("prefs").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(self.tr("language"));
                    ui.horizontal(|ui| {
                        for (l, name) in [(Lang::Pt, "Português"), (Lang::En, "English")] {
                            if ui.selectable_label(self.lang == l, name).clicked() {
                                self.lang = l;
                                self.store.set_setting("lang", l.code());
                            }
                        }
                    });
                    ui.end_row();
                    ui.label(self.tr("theme"));
                    ui.horizontal(|ui| {
                        for (dark, key) in [(true, "dark"), (false, "light")] {
                            if ui.selectable_label(self.dark == dark, t(self.lang, key)).clicked() {
                                self.dark = dark;
                                ui.ctx().set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
                                self.store.set_setting("theme", if dark { "dark" } else { "light" });
                            }
                        }
                    });
                    ui.end_row();
                    ui.label(self.tr("data"));
                    ui.horizontal(|ui| {
                        let root = crate::paths::root().to_string_lossy().into_owned();
                        ui.label(RichText::new(&root).monospace().small());
                        if ui.small_button(self.tr("open")).clicked() {
                            open_path(&root);
                        }
                    });
                    ui.end_row();
                });
                ui.separator();
                ui.label(RichText::new(self.tr("providers")).strong());
                match &detected {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(self.tr("detecting"));
                        });
                    }
                    Some(list) => {
                        egui::Grid::new("providers").striped(true).num_columns(3).show(ui, |ui| {
                            for d in list {
                                let def = providers::def(d.id);
                                ui.label(if d.available { "✅" } else { "—" });
                                ui.label(def.label);
                                let detail = if let Some(p) = &d.path {
                                    format!("{}  {}", d.version.clone().unwrap_or_default(), p)
                                } else if !d.models.is_empty() {
                                    format!("{} {}", d.models.len(), t(self.lang, "models"))
                                } else if !d.available {
                                    def.install_hint.to_string()
                                } else {
                                    String::new()
                                };
                                ui.label(RichText::new(detail).small().weak());
                                ui.end_row();
                            }
                        });
                    }
                }
                ui.separator();
                ui.label(RichText::new(self.tr("warning")).small().color(Color32::from_rgb(0xE0, 0xA0, 0x40)));
                ui.add_space(4.0);
                ui.label(RichText::new(self.tr("about")).strong());
                ui.label(RichText::new(self.tr("about_text")).small());
                ui.label(RichText::new(format!("OpenRust {}", env!("CARGO_PKG_VERSION"))).small().weak());
            });
        if !open {
            self.show_settings = false;
        }
    }
}
