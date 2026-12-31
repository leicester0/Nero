//! Native Rust desktop recreation of the saved Nero workspace reference.
//! Shared same-conversation PreviewTabs state from the web renderer, real
//! local session store, independent dock and Activity/Files/Customize overlay.
pub mod store;
pub use store::Store;

use eframe::egui::{
    self, Align, Color32, Context, Frame, Layout, Rect, RichText, ScrollArea, Ui, Vec2,
};
use nero_server::native_workspace::{title, PreviewTabs, Session, VisibleMessage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayTab {
    Activity,
    Files,
    Customize,
}

#[derive(Clone, Debug, Default)]
pub struct LayoutProof {
    pub sidebar: Option<Rect>,
    pub chat: Option<Rect>,
    pub dock: Option<Rect>,
    pub overlay: Option<Rect>,
    pub tab_rects: Vec<Rect>,
    pub visible_tab_titles: Vec<String>,
}

#[derive(Clone, Copy)]
struct Palette {
    canvas: Color32,
    sidebar: Color32,
    panel: Color32,
    text: Color32,
    muted: Color32,
    line: Color32,
    selection: Color32,
    user: Color32,
    assistant: Color32,
    composer: Color32,
}
impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                canvas: Color32::from_rgb(24, 24, 24),
                sidebar: Color32::from_rgb(32, 32, 32),
                panel: Color32::from_rgb(36, 36, 36),
                text: Color32::from_rgb(244, 244, 245),
                muted: Color32::from_rgb(180, 180, 183),
                line: Color32::from_rgb(69, 69, 72),
                selection: Color32::from_rgb(48, 48, 50),
                user: Color32::from_rgb(0, 122, 187),
                assistant: Color32::from_rgb(36, 36, 36),
                composer: Color32::from_rgb(54, 54, 54),
            }
        } else {
            Self {
                canvas: Color32::WHITE,
                sidebar: Color32::from_rgb(247, 247, 248),
                panel: Color32::WHITE,
                text: Color32::from_rgb(32, 33, 35),
                muted: Color32::from_rgb(95, 99, 104),
                line: Color32::from_rgb(217, 218, 221),
                selection: Color32::from_rgb(231, 232, 233),
                user: Color32::from_rgb(0, 122, 187),
                assistant: Color32::from_rgb(240, 240, 241),
                composer: Color32::from_rgb(247, 247, 248),
            }
        }
    }
}

pub struct Desktop {
    store: Option<Store>,
    sessions: Vec<Session>,
    selected: Option<Session>,
    messages: Vec<VisibleMessage>,
    tabs: PreviewTabs,
    overlay_open: bool,
    overlay_tab: OverlayTab,
    picker_open: bool,
    sidebar_collapsed: bool,
    show_settings: bool,
    search_open: bool,
    search: String,
    dark: Option<bool>,
    notice: Option<String>,
    pub last_layout: LayoutProof,
}

impl Desktop {
    pub fn from_store(store: Store) -> Self {
        let mut app = Self::empty();
        app.store = Some(store);
        app.refresh();
        app
    }
    fn empty() -> Self {
        Self {
            store: None,
            sessions: vec![],
            selected: None,
            messages: vec![],
            tabs: PreviewTabs::default(),
            overlay_open: false,
            overlay_tab: OverlayTab::Activity,
            picker_open: false,
            sidebar_collapsed: false,
            show_settings: false,
            search_open: false,
            search: String::new(),
            dark: None,
            notice: None,
            last_layout: LayoutProof::default(),
        }
    }
    fn refresh(&mut self) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.clear_previews();
        match store.recent() {
            Ok(sessions) => {
                let next = self
                    .selected
                    .as_ref()
                    .map(|s| s.id.as_str())
                    .filter(|id| sessions.iter().any(|s| s.id == *id))
                    .map(str::to_owned)
                    .or_else(|| sessions.first().map(|s| s.id.clone()));
                self.sessions = sessions;
                self.notice = None;
                self.selected = None;
                self.messages.clear();
                if let Some(id) = next {
                    self.select(&id);
                }
            }
            Err(err) => {
                self.sessions.clear();
                self.selected = None;
                self.messages.clear();
                self.notice = Some(err.into());
            }
        }
    }
    fn clear_previews(&mut self) {
        self.tabs = PreviewTabs::default();
        self.picker_open = false;
    }
    fn select(&mut self, id: &str) {
        self.clear_previews();
        self.overlay_open = false;
        self.show_settings = false;
        self.selected = None;
        self.messages.clear();
        match self.store.as_ref().map(|s| s.load(id)) {
            Some(Ok((session, msgs))) => {
                self.selected = Some(session);
                self.messages = msgs;
                self.notice = None;
            }
            Some(Err(err)) => self.notice = Some(err.into()),
            None => self.notice = Some("Store not connected.".into()),
        }
    }
    fn create(&mut self) {
        match self.store.as_ref().map(Store::create_empty) {
            Some(Ok(id)) => {
                self.refresh();
                self.select(&id);
            }
            Some(Err(e)) => self.notice = Some(e.into()),
            None => self.notice = Some("Store not connected.".into()),
        }
    }
    pub fn open_preview(&mut self, id: i64) {
        if self.selected.is_none()
            || !self
                .messages
                .iter()
                .any(|m| m.id == id && m.assistant && !m.text.trim().is_empty())
        {
            return;
        }
        self.tabs = self.tabs.add(id);
        self.picker_open = false;
    }
    fn remove_preview(&mut self, id: i64) {
        self.tabs = self.tabs.close(id);
        if self.tabs.open.is_empty() {
            self.picker_open = false;
        }
    }
    fn choose_preview(&mut self, id: i64) {
        if self.tabs.open.contains(&id) && self.messages.iter().any(|m| m.id == id && m.assistant) {
            self.tabs.active = Some(id);
        }
    }
    fn tabs_valid(&mut self) {
        self.tabs = PreviewTabs::resolve(&self.messages, &self.tabs.open, self.tabs.active);
        if self.tabs.open.is_empty() {
            self.picker_open = false;
        }
    }
    fn paint_avatar(ui: &mut Ui, size: f32, p: Palette) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), size * 0.5, p.selection);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "N",
            egui::FontId::proportional(size * 0.55),
            p.text,
        );
    }

    fn sidebar(&mut self, ui: &mut Ui, p: Palette) {
        ui.horizontal(|ui| {
            if !self.sidebar_collapsed {
                Self::paint_avatar(ui, 32., p);
                ui.label(RichText::new("Nero").size(19.).strong());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if outline_button(ui, "sidebar", None, true, p)
                    .on_hover_text("Toggle sidebar")
                    .clicked()
                {
                    self.sidebar_collapsed = !self.sidebar_collapsed;
                }
            });
        });
        ui.add_space(12.);
        if !self.sidebar_collapsed {
            ui.label(RichText::new("Workspace").size(11.).color(p.muted));
        }
        if outline_button(
            ui,
            "new",
            (!self.sidebar_collapsed).then_some("New chat"),
            self.store.is_some(),
            p,
        )
        .clicked()
        {
            self.create();
        }
        if outline_button(
            ui,
            "search",
            (!self.sidebar_collapsed).then_some("Search conversations"),
            true,
            p,
        )
        .clicked()
        {
            self.search_open = !self.search_open;
        }
        if self.sidebar_collapsed {
            return;
        }
        if self.search_open {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search recent conversations"),
            );
        }
        for (name, label) in [("folder", "Projects"), ("plugins", "Plugins")] {
            outline_button(ui, name, Some(label), false, p).on_hover_text("Not connected yet");
        }
        if outline_button(ui, "overview", Some("Overview"), true, p).clicked() {
            self.selected = None;
            self.messages.clear();
            self.clear_previews();
            self.overlay_open = false;
            self.show_settings = false;
        }
        outline_button(ui, "document", Some("Tickets"), false, p)
            .on_hover_text("Task board not connected");
        ui.add_space(10.);
        ui.label(RichText::new("Operations").size(11.).color(p.muted));
        for (name, label) in [
            ("usage", "Usage"),
            ("learning", "Learning"),
            ("schedule", "Schedules"),
            ("review", "Review inbox"),
            ("monitor", "Monitoring"),
            ("document", "Logs"),
        ] {
            outline_button(ui, name, Some(label), false, p).on_hover_text("Not connected yet");
        }
        ui.add_space(10.);
        ui.label(RichText::new("Configuration").size(11.).color(p.muted));
        outline_button(ui, "skills", Some("Skills"), false, p).on_hover_text("Not connected yet");
        if outline_button(ui, "settings", Some("Settings"), true, p).clicked() {
            self.show_settings = true;
            self.clear_previews();
            self.overlay_open = false;
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Sessions").size(11.).color(p.muted));
            if ui.small_button("Refresh").clicked() {
                self.refresh();
            }
        });
        let selected = self.selected.as_ref().map(|s| s.id.clone());
        let mut clicked = None;
        let query = self.search.to_lowercase();
        for session in &self.sessions {
            if !self.search_open || session.title.to_lowercase().contains(&query) {
                let label = clip_title(&session.title, 31);
                if ui
                    .selectable_label(selected.as_deref() == Some(session.id.as_str()), label)
                    .on_hover_text(&session.title)
                    .clicked()
                {
                    clicked = Some(session.id.clone())
                }
            }
        }
        if let Some(id) = clicked {
            self.select(&id);
        }
        if self.sessions.is_empty() {
            ui.label(
                RichText::new("No native conversations loaded")
                    .size(12.)
                    .color(p.muted),
            );
        }
        ui.add_space(12.);
        ui.label(
            RichText::new("Nero · Native workspace")
                .size(12.)
                .color(p.muted),
        );
    }

    fn dock(&mut self, ui: &mut Ui, p: Palette) {
        let mut activate = None;
        let mut close = None;
        let mut plus = false;
        ScrollArea::horizontal()
            .id_salt("artifact-tab-scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for &id in &self.tabs.open {
                        let Some(msg) = self.messages.iter().find(|m| m.id == id && m.assistant)
                        else {
                            continue;
                        };
                        let is_active = self.tabs.active == Some(id);
                        let caption = title(&msg.text);
                        let chip = Frame::new()
                            .fill(if is_active { p.selection } else { p.panel })
                            .corner_radius(egui::CornerRadius::same(9))
                            .inner_margin(egui::Margin::same(3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let resp = outline_button(
                                        ui,
                                        "document",
                                        Some(&clip_title(&caption, 22)),
                                        true,
                                        p,
                                    )
                                    .on_hover_text(&caption);
                                    if resp.clicked() {
                                        activate = Some(id);
                                    }
                                    if outline_button(ui, "close", None, true, p)
                                        .on_hover_text("Close preview")
                                        .clicked()
                                    {
                                        close = Some(id);
                                    }
                                });
                            });
                        self.last_layout.tab_rects.push(chip.response.rect);
                        self.last_layout.visible_tab_titles.push(caption);
                    }
                    if ui
                        .button(RichText::new("+").size(23.))
                        .on_hover_text("Add saved answer preview")
                        .clicked()
                    {
                        plus = true;
                    }
                })
            });
        if let Some(id) = activate {
            self.choose_preview(id);
        }
        if let Some(id) = close {
            self.remove_preview(id);
        }
        if plus {
            self.picker_open = !self.picker_open;
        }
        if self.picker_open {
            let mut choice = None;
            Frame::new()
                .fill(p.panel)
                .stroke(egui::Stroke::new(1., p.line))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.label(RichText::new("Saved answers").strong());
                    let mut found = false;
                    for m in &self.messages {
                        if m.assistant
                            && !m.text.trim().is_empty()
                            && !self.tabs.open.contains(&m.id)
                        {
                            found = true;
                            if outline_button(
                                ui,
                                "document",
                                Some(&clip_title(&title(&m.text), 32)),
                                true,
                                p,
                            )
                            .clicked()
                            {
                                choice = Some(m.id);
                            }
                        }
                    }
                    if !found {
                        ui.label(
                            RichText::new("No other saved answers in this conversation.")
                                .color(p.muted),
                        );
                    }
                });
            if let Some(id) = choice {
                self.open_preview(id);
            }
        }
        ui.separator();
        if let Some(msg) = self
            .messages
            .iter()
            .find(|m| Some(m.id) == self.tabs.active && m.assistant)
        {
            ui.heading(title(&msg.text));
            ui.label(
                RichText::new("Saved conversation answer · read only")
                    .size(12.)
                    .color(p.muted),
            );
            ScrollArea::vertical()
                .id_salt("preview-body")
                .show(ui, |ui| {
                    ui.label(&msg.text);
                });
        }
    }

    fn central(&mut self, ui: &mut Ui, p: Palette) {
        let was_settings = self.show_settings;
        if was_settings {
            ui.heading("Settings");
            ui.label("Read-only local profile");
            ui.label(format!(
                "Recent native conversations: {}",
                self.sessions.len()
            ));
            ui.label("Model and tool controls are not connected yet.");
            ui.horizontal(|ui| {
                if ui.button("System theme").clicked() {
                    self.dark = None;
                }
                if ui.button("Light").clicked() {
                    self.dark = Some(false);
                }
                if ui.button("Dark").clicked() {
                    self.dark = Some(true);
                }
            });
            if ui.button("Back to conversation").clicked() {
                self.show_settings = false;
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new("Local profile").size(12.).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if outline_button(ui, "activity", None, true, p)
                    .on_hover_text("Activity, Files and Customize")
                    .clicked()
                {
                    self.overlay_open = !self.overlay_open;
                }
            });
        });
        ui.vertical_centered(|ui| {
            Self::paint_avatar(ui, 32., p);
            ui.label(RichText::new("Nero").strong().size(16.));
            if let Some(s) = &self.selected {
                ui.label(RichText::new(&s.title).strong().size(18.));
                ui.label(
                    RichText::new("Latest 50 visible messages")
                        .size(12.)
                        .color(p.muted),
                );
            }
        });
        if let Some(err) = &self.notice {
            ui.label(RichText::new(err).color(p.muted));
        }
        if self.selected.is_none() {
            ui.add_space(ui.available_height().min(220.) * 0.3);
            ui.vertical_centered(|ui| {
                ui.heading("Nero workspace");
                ui.label("Open a saved local conversation, or create a new chat.");
            });
            return;
        }
        let available = ui.available_height();
        let mut preview = None;
        ScrollArea::vertical()
            .id_salt("chat-messages")
            .max_height((available - 96.).max(50.))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.messages.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.heading("What can I help with?");
                        ui.label(RichText::new("No saved messages yet").color(p.muted));
                    });
                }
                for msg in &self.messages {
                    let fill = if msg.assistant { p.assistant } else { p.user };
                    let fg = if msg.assistant {
                        p.text
                    } else {
                        Color32::WHITE
                    };
                    let layout = if msg.assistant {
                        Layout::left_to_right(Align::Min)
                    } else {
                        Layout::right_to_left(Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        Frame::new()
                            .fill(fill)
                            .corner_radius(egui::CornerRadius::same(23))
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_max_width(ui.available_width().min(620.) * 0.86);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(if msg.assistant { "Nero" } else { "You" })
                                            .size(12.)
                                            .color(fg)
                                            .strong(),
                                    );
                                    ui.label(RichText::new(&msg.text).color(fg));
                                    if msg.assistant && !msg.text.trim().is_empty() {
                                        if outline_button(ui, "document", Some("Preview"), true, p)
                                            .clicked()
                                        {
                                            preview = Some(msg.id);
                                        }
                                    }
                                });
                            });
                    });
                    ui.add_space(8.);
                }
            });
        if let Some(id) = preview {
            self.open_preview(id);
        }
        Frame::new()
            .fill(p.composer)
            .corner_radius(egui::CornerRadius::same(25))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        false,
                        egui::TextEdit::singleline(&mut String::new())
                            .hint_text("Interactive sending is not connected yet")
                            .desired_width(ui.available_width().max(40.) - 44.),
                    );
                    outline_button(ui, "send", None, false, p)
                        .on_hover_text("Trusted approval bridge not connected");
                });
            });
        ui.label(
            RichText::new(
                "Read-only restoration mode. Sending requires the trusted approval bridge.",
            )
            .size(11.)
            .color(p.muted),
        );
    }

    fn overlay(&mut self, ctx: &Context, chat: Rect, p: Palette) {
        if !self.overlay_open {
            return;
        }
        let width = 300f32.min(chat.width().max(100.) - 16.);
        let height = (chat.height() - 65.).max(100.);
        let pos = egui::pos2(chat.right() - width - 8., chat.top() + 45.);
        let area=egui::Area::new(egui::Id::new("nero-agent-overlay")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx,|ui|{
            Frame::new().fill(p.panel).stroke(egui::Stroke::new(1.,p.line)).corner_radius(egui::CornerRadius::same(17)).inner_margin(egui::Margin::same(12)).show(ui,|ui|{
                ui.set_min_width(width-24.);ui.set_max_width(width-24.);ui.set_min_height(height-24.);ui.set_max_height(height-24.);
                ui.vertical_centered(|ui|{Self::paint_avatar(ui,52.,p);ui.label(RichText::new("Nero").size(20.).strong());ui.label(RichText::new("Selected agent workspace").color(p.muted).size(12.));});
                ui.horizontal(|ui|{
                    for (tab,label) in [(OverlayTab::Activity,"Activity"),(OverlayTab::Files,"Files"),(OverlayTab::Customize,"Customize")]{
                        if ui.selectable_label(self.overlay_tab==tab,label).clicked(){self.overlay_tab=tab;}
                    }
                });
                ui.separator();
                ScrollArea::vertical().id_salt("overlay-body").max_height((height-130.).max(50.)).show(ui,|ui|{
                    match self.overlay_tab{
                        OverlayTab::Activity=>{ui.label(RichText::new("In progress").strong().color(p.muted));ui.label("Task board integration is not yet restored.");ui.add_space(12.);ui.label(RichText::new("Completed").strong().color(p.muted));ui.label("No task history loaded.");}
                        OverlayTab::Files=>{ui.heading("Project files");ui.label("No reviewed project folder loaded. File access requires a separately reviewed scope.");}
                        OverlayTab::Customize=>{ui.heading("Agent settings");ui.label("Read-only loaded profile");ui.label(format!("Recent conversations: {}",self.sessions.len()));if ui.button("Open settings").clicked(){self.show_settings=true;self.clear_previews();self.overlay_open=false;}}
                    }
                });
            });
        });
        self.last_layout.overlay = Some(area.response.rect);
    }

    /// Paint the actual widget layout, also callable in non-GPU regression tests.
    pub fn paint(&mut self, ctx: &Context) {
        self.tabs_valid();
        self.last_layout = LayoutProof::default();
        let dark = self.dark.unwrap_or_else(|| ctx.style().visuals.dark_mode);
        let p = Palette::new(dark);
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = p.canvas;
        visuals.window_fill = p.panel;
        visuals.widgets.inactive.bg_fill = p.panel;
        visuals.selection.bg_fill = p.selection;
        ctx.set_visuals(visuals);
        let width = ctx.screen_rect().width();
        let left = if self.sidebar_collapsed {
            56.
        } else {
            (width * 0.139).clamp(190., 260.)
        };
        let r = if width > 760. {
            egui::SidePanel::left("left-rail")
                .resizable(false)
                .exact_width(left)
                .frame(
                    Frame::new()
                        .fill(p.sidebar)
                        .inner_margin(egui::Margin::same(9)),
                )
                .show(ctx, |ui| {
                    ScrollArea::vertical()
                        .id_salt("sidebar-scroll")
                        .show(ui, |ui| self.sidebar(ui, p));
                })
                .response
                .rect
        } else {
            egui::TopBottomPanel::top("compact-menu")
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(p.sidebar)
                        .inner_margin(egui::Margin::same(8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        Self::paint_avatar(ui, 30., p);
                        ui.label(RichText::new("Nero").strong());
                        if ui.button("Menu").clicked() {
                            self.sidebar_collapsed = !self.sidebar_collapsed;
                        }
                    });
                    if !self.sidebar_collapsed {
                        ScrollArea::vertical()
                            .max_height(120.)
                            .show(ui, |ui| self.sidebar(ui, p));
                    }
                })
                .response
                .rect
        };
        self.last_layout.sidebar = Some(r);
        if !self.tabs.open.is_empty() && !self.show_settings {
            let dock = if width > 1100. {
                egui::SidePanel::right("artifact-dock")
                    .resizable(false)
                    .exact_width((width * 0.375).clamp(280., 580.))
                    .frame(
                        Frame::new()
                            .fill(p.panel)
                            .inner_margin(egui::Margin::same(13)),
                    )
                    .show(ctx, |ui| self.dock(ui, p))
                    .response
                    .rect
            } else {
                egui::TopBottomPanel::bottom("compact-artifact-dock")
                    .resizable(false)
                    .exact_height((ctx.screen_rect().height() * 0.35).max(140.))
                    .frame(
                        Frame::new()
                            .fill(p.panel)
                            .inner_margin(egui::Margin::same(10)),
                    )
                    .show(ctx, |ui| self.dock(ui, p))
                    .response
                    .rect
            };
            self.last_layout.dock = Some(dock);
        }
        let chat = egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.canvas)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| self.central(ui, p))
            .response
            .rect;
        self.last_layout.chat = Some(chat);
        if !self.show_settings {
            self.overlay(ctx, chat, p);
        }
    }
}
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.paint(ctx);
    }
}

fn clip_title(s: &str, max: usize) -> String {
    let text: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        format!("{text}…")
    } else {
        text
    }
}

/// Unified small outline icon family: draw via native egui painter, no emoji
/// substitution, remote fonts, screenshots, or inaccessible icon-only text.
fn outline_button(
    ui: &mut Ui,
    name: &str,
    label: Option<&str>,
    enabled: bool,
    p: Palette,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let w = if let Some(text) = label {
            (text.chars().count() as f32 * 6.8 + 28.).min(ui.available_width().max(24.))
        } else {
            28.
        };
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(w.max(25.), 28.), egui::Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 7., p.selection);
        }
        let color = if enabled { p.text } else { p.muted };
        let icon_rect = Rect::from_min_size(rect.min + egui::vec2(5., 5.), egui::vec2(18., 18.));
        draw_icon(ui, icon_rect, name, color);
        if let Some(text) = label {
            ui.painter().text(
                rect.min + egui::vec2(28., 14.),
                egui::Align2::LEFT_CENTER,
                text,
                egui::FontId::proportional(13.),
                color,
            );
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label.unwrap_or(name))
        });
        response
    })
    .inner
}
fn draw_icon(ui: &Ui, rect: Rect, name: &str, color: Color32) {
    let paths: &[&[(f32, f32)]] = match name {
        "sidebar" => &[
            &[(3., 5.), (21., 5.), (21., 19.), (3., 19.), (3., 5.)],
            &[(9., 5.), (9., 19.)],
        ],
        "new" => &[
            &[(13., 4.), (4., 4.), (4., 20.), (20., 20.), (20., 11.)],
            &[
                (11., 13.),
                (11., 10.),
                (18., 3.),
                (21., 6.),
                (14., 13.),
                (11., 13.),
            ],
        ],
        "search" => &[
            &[
                (16., 10.),
                (15., 6.),
                (12., 4.),
                (8., 4.),
                (5., 6.),
                (4., 10.),
                (5., 14.),
                (8., 16.),
                (12., 16.),
                (15., 14.),
                (16., 10.),
            ],
            &[(15., 15.), (21., 21.)],
        ],
        "folder" => &[&[
            (3., 7.),
            (3., 5.),
            (10., 5.),
            (12., 8.),
            (21., 8.),
            (21., 19.),
            (3., 19.),
            (3., 7.),
        ]],
        "close" => &[&[(6., 6.), (18., 18.)], &[(6., 18.), (18., 6.)]],
        "activity" => &[&[
            (2., 12.),
            (6., 12.),
            (9., 5.),
            (14., 19.),
            (17., 12.),
            (22., 12.),
        ]],
        "settings" => &[
            &[(4., 6.), (20., 6.)],
            &[(7., 3.), (7., 9.)],
            &[(4., 12.), (20., 12.)],
            &[(16., 9.), (16., 15.)],
            &[(4., 18.), (20., 18.)],
            &[(10., 15.), (10., 21.)],
        ],
        "send" => &[
            &[(12., 20.), (12., 4.)],
            &[(5., 11.), (12., 4.), (19., 11.)],
        ],
        "plugins" => &[
            &[(8., 3.), (8., 8.)],
            &[(16., 3.), (16., 8.)],
            &[
                (5., 8.),
                (19., 8.),
                (19., 13.),
                (16., 17.),
                (8., 17.),
                (5., 13.),
                (5., 8.),
            ],
            &[(12., 17.), (12., 21.)],
        ],
        "overview" => &[
            &[(3., 3.), (10., 3.), (10., 10.), (3., 10.), (3., 3.)],
            &[(14., 3.), (21., 3.), (21., 10.), (14., 10.), (14., 3.)],
            &[(3., 14.), (10., 14.), (10., 21.), (3., 21.), (3., 14.)],
            &[(14., 14.), (21., 14.), (21., 21.), (14., 21.), (14., 14.)],
        ],
        "usage" => &[
            &[(3., 3.), (3., 21.), (21., 21.)],
            &[(7., 17.), (7., 12.)],
            &[(12., 17.), (12., 8.)],
            &[(17., 17.), (17., 4.)],
        ],
        "learning" => &[
            &[
                (3., 5.),
                (8., 4.),
                (12., 7.),
                (16., 4.),
                (21., 5.),
                (21., 19.),
                (16., 18.),
                (12., 21.),
                (8., 18.),
                (3., 19.),
                (3., 5.),
            ],
            &[(12., 7.), (12., 21.)],
        ],
        "schedule" => &[
            &[(3., 6.), (21., 6.), (21., 21.), (3., 21.), (3., 6.)],
            &[(7., 3.), (7., 9.)],
            &[(17., 3.), (17., 9.)],
            &[(3., 11.), (21., 11.)],
        ],
        "review" => &[
            &[
                (12., 3.),
                (20., 6.),
                (20., 13.),
                (16., 18.),
                (12., 21.),
                (8., 18.),
                (4., 13.),
                (4., 6.),
                (12., 3.),
            ],
            &[(8., 12.), (11., 15.), (16., 9.)],
        ],
        "monitor" => &[
            &[(3., 4.), (21., 4.), (21., 17.), (3., 17.), (3., 4.)],
            &[(8., 21.), (16., 21.)],
            &[(12., 17.), (12., 21.)],
        ],
        "skills" => &[&[
            (12., 3.),
            (14., 9.),
            (21., 12.),
            (14., 15.),
            (12., 21.),
            (10., 15.),
            (3., 12.),
            (10., 9.),
            (12., 3.),
        ]],
        _ => &[
            &[
                (5., 3.),
                (15., 3.),
                (19., 7.),
                (19., 21.),
                (5., 21.),
                (5., 3.),
            ],
            &[(15., 3.), (15., 7.), (19., 7.)],
            &[(8., 11.), (16., 11.)],
            &[(8., 15.), (16., 15.)],
        ],
    };
    let scale = rect.width() / 24.;
    for path in paths {
        let pts = path
            .iter()
            .map(|&(x, y)| rect.min + egui::vec2(x * scale, y * scale))
            .collect();
        ui.painter()
            .add(egui::Shape::line(pts, egui::Stroke::new(1.4, color)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_store_scope_and_creation() {
        let home = tempfile::tempdir().unwrap();
        let p = nero_agent::session_persistence::SessionPersistence::new(home.path());
        for (id, platform) in [("native", "http"), ("foreign", "cli")] {
            p.persist_session(
                id,
                &[
                    nero_core::Message::user("one"),
                    nero_core::Message::assistant("two"),
                ],
                None,
                Some(platform),
                None,
                None,
            )
            .unwrap();
        }
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('native','tool','private tool fixture','fixture')",[]).unwrap();
        let store = Store::new(home.path().to_path_buf());
        assert_eq!(store.recent().unwrap().len(), 1);
        assert_eq!(store.load("native").unwrap().1.len(), 2);
        assert!(store.load("foreign").is_err());
        assert!(store.load("../foreign").is_err());
        let id = store.create_empty().unwrap();
        assert!(store.load(&id).unwrap().1.is_empty());
    }
    #[test]
    fn actual_egui_paint_keeps_overlay_and_dock_independent() {
        let mut desktop = Desktop::empty();
        desktop.selected = Some(Session {
            id: "fixture".into(),
            title: "Synthetic conversation".into(),
        });
        desktop.messages = vec![
            VisibleMessage {
                id: 1,
                assistant: false,
                text: "user message".into(),
            },
            VisibleMessage {
                id: 2,
                assistant: true,
                text: "first saved answer".into(),
            },
            VisibleMessage {
                id: 3,
                assistant: true,
                text: "second saved answer".into(),
            },
        ];
        desktop.open_preview(1);
        desktop.open_preview(999);
        assert!(desktop.tabs.open.is_empty());
        desktop.open_preview(2);
        desktop.open_preview(3);
        assert_eq!(desktop.tabs.open, vec![2, 3]);
        let ctx = Context::default();
        fn frame(ctx: &Context, app: &mut Desktop, width: f32) -> usize {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 900.),
                )),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| app.paint(ctx));
            out.shapes.len()
        }
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        let before = desktop.last_layout.clone();
        assert!(before.dock.is_some() && before.overlay.is_none());
        assert_eq!(before.tab_rects.len(), 2);
        desktop.overlay_open = true;
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        let after = desktop.last_layout.clone();
        assert_eq!(before.chat, after.chat);
        assert_eq!(before.dock, after.dock);
        let overlay = after.overlay.unwrap();
        let chat = after.chat.unwrap();
        assert!(chat.intersects(overlay));
        assert!(overlay.height() > chat.height() * 0.7);
        desktop.overlay_tab = OverlayTab::Files;
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        assert!(desktop.last_layout.dock.is_some());
        desktop.remove_preview(3);
        assert_eq!(desktop.tabs.active, Some(2));
        desktop.remove_preview(2);
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        assert!(desktop.last_layout.dock.is_none());
        desktop.open_preview(2);
        assert!(frame(&Context::default(), &mut desktop, 420.) > 0);
        assert!(desktop.last_layout.dock.is_some());
    }
}
