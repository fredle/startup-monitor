//! The full window, and the entry point for both ways the app runs.
//!
//! Run with `--collect` (at sign-in) it watches with no egui at all: the
//! collector, a tray icon and a small GDI overlay (`overlay.rs`), a few
//! megabytes in all. The full window is this egui app in a process of its
//! own, started only when the user opens it; while a sign-in is being
//! watched it shows it live through `live.rs`, and when it closes its
//! memory goes back to Windows. The footer with the auto-update toggle and
//! version is required on every factory app.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Layout, Rect, RichText, Sense, pos2, vec2};

use crate::history::{self, BootRecord, ItemRecord, Mode, Status};
use crate::i18n::{self, Lang, fill, t};
use crate::monitor::{self, Metrics};
use crate::shots::Shots;
use crate::startup::{Item, Kind, Source};
use crate::theme::{self, Icon, Palette, Tone};
use crate::{autostart, win};

const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 680.0;
/// How many scenes screenshot mode captures (see `show_scene`).
const SHOT_SCENES: usize = 4;

/// The app's own icon for the title bar and taskbar, drawn by
/// `assets/make-icon.ps1`. Without it the window shows egui's logo.
fn window_icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../assets/icon-64.rgba").to_vec(),
        width: 64,
        height: 64,
    }
}

pub fn run(args: Vec<String>) -> eframe::Result<()> {
    let shots = args.iter().any(|a| a == "--shots");
    if !shots && args.iter().any(|a| a == autostart::COLLECT_ARG) {
        collect(&args);
        return Ok(());
    }
    // One full window: opening it again brings the open one forward.
    let _window_guard = if shots {
        None
    } else {
        let guard = win::single_instance(&format!(r"Local\{}Window", crate::brand::ID));
        if guard.is_none() {
            win::focus_existing_window();
            return Ok(());
        }
        guard
    };
    if !shots {
        resume_watching();
    }
    let viewport = egui::ViewportBuilder::default()
        .with_title(crate::brand::NAME)
        .with_icon(window_icon())
        .with_inner_size([WIDTH, HEIGHT])
        .with_min_inner_size([520.0, 560.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(crate::brand::NAME, options, Box::new(move |cc| Ok(Box::new(App::new(&args, &cc.egui_ctx)))))
}

/// Opened by hand while this sign-in is still starting up, after the
/// collector was quit: start it again, so the tray icon, the overlay and the
/// live view come back, and give it a moment to appear for `live::attach`.
fn resume_watching() {
    let settings = crate::settings::load();
    if !settings.watch || win::mutex_exists(crate::brand::COLLECTOR_MUTEX) || !monitor::startup_in_progress() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(autostart::COLLECT_ARG);
    if settings.early {
        cmd.arg(autostart::EARLY_ARG);
    }
    if cmd.spawn().is_err() {
        return;
    }
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if crate::live::collector_running() {
            return;
        }
    }
}

/// Watches this sign-in: the collector, the tray icon and the overlay, with
/// no egui. Never returns: the collector ends the process when done.
fn collect(args: &[String]) {
    let settings = crate::settings::load();
    if !settings.watch {
        return;
    }
    // One collector per session, even if both the Run entry and the early
    // task fire.
    let Some(_guard) = win::single_instance(crate::brand::COLLECTOR_MUTEX) else { return };
    // Anything a pause in an earlier run left frozen carries on.
    crate::pause::release_all();
    win::dpi_aware();
    let mode = if args.iter().any(|a| a == autostart::EARLY_ARG) { Mode::Early } else { Mode::Standard };
    let handle = monitor::spawn(mode, settings.delayed.clone(), || {
        crate::tray::refresh();
        crate::overlay::refresh();
    });
    crate::tray::start(handle.clone());
    crate::overlay::run(handle);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Items,
    Timeline,
    Cost,
}

const TABS: [Tab; 3] = [Tab::Items, Tab::Timeline, Tab::Cost];

fn tab_label(tab: Tab) -> &'static str {
    match tab {
        Tab::Items => t().tab_items,
        Tab::Timeline => t().tab_timeline,
        Tab::Cost => t().tab_cost,
    }
}

/// What the window shows this frame.
#[derive(Clone)]
struct View {
    record: BootRecord,
    /// Time-to-usable of earlier boots, oldest first.
    totals: Vec<u64>,
    /// Live readings, while the collector runs.
    metrics: Option<Metrics>,
    /// The boot is over and the record is final.
    done: bool,
    /// The startup list has been read.
    listed: bool,
    /// What "usable" is waiting for once everything has started.
    holding: Option<String>,
}

enum Action {
    End(Item),
    EndWhenSeen(Item),
    TurnOff(Item),
    Delay(Item),
    Undelay(Item),
    TurnOn(Item),
}

pub struct App {
    settings: crate::settings::Settings,
    version: String,
    /// "What would make this better?" (src/feedback.rs).
    feedback: crate::feedback::Feedback,
    shots: Option<Shots>,
    live: Option<monitor::Handle>,
    /// The East Asian fallback fonts are loaded.
    wide_fonts: bool,
    /// Showing the first-launch question about starting earlier.
    ask_early: bool,
    /// Normal launch: the last boot and its predecessors' totals.
    report: Option<(BootRecord, Vec<u64>)>,
    /// Normal launch with no history: what is set to start.
    configured: Arc<Mutex<Option<Vec<Item>>>>,
    /// Screenshot mode's made-up view.
    fake: Option<View>,
    tab: Tab,
    open_row: Option<String>,
    show_services: bool,
    options: bool,
    note: Option<(String, Tone, f64)>,
    /// A "pause the rest" in progress, as of this frame.
    pause: Option<crate::pause::PauseView>,
}

impl App {
    fn new(args: &[String], ctx: &egui::Context) -> Self {
        theme::apply(ctx);
        // A sign-in still being watched: show it live.
        let live = if args.iter().any(|a| a == "--shots") {
            None
        } else {
            let repaint = ctx.clone();
            crate::live::attach(move || repaint.request_repaint())
        };
        // The wide fonts are a big read: not while startup is being timed.
        let timing = live.as_ref().is_some_and(|h| !h.shared.lock().unwrap().done);
        theme::install_fonts(ctx, !timing, i18n::current());
        // For checking both looks without changing Windows' setting.
        if let Some(theme) = crate::shots::theme_from_args(args) {
            ctx.set_theme(theme);
        }
        let shots = Shots::from_args(args);
        let mut app = Self {
            settings: crate::settings::load(),
            version: crate::update::current_version(),
            feedback: {
                let mut f = crate::feedback::Feedback::default();
                f.set_texts(i18n::current().feedback_texts());
                f
            },
            shots,
            live: None,
            wide_fonts: !timing,
            ask_early: false,
            report: None,
            configured: Arc::new(Mutex::new(None)),
            fake: None,
            tab: if args.windows(2).any(|a| a[0] == "--tab" && a[1] == "cost") { Tab::Cost } else { Tab::Items },
            open_row: None,
            show_services: false,
            options: false,
            note: None,
            pause: None,
        };
        if app.shots.is_some() {
            // Screenshots show the app as a new user first sees it.
            ctx.set_pixels_per_point(1.0);
            app.settings = crate::settings::Settings::default();
            app.version = env!("CARGO_PKG_VERSION").to_owned();
            return app;
        }
        if !app.settings.set_up {
            // First run: watch from the next sign-in, the default.
            if app.settings.watch && !app.settings.early {
                autostart::set_standard(true);
            }
            app.settings.set_up = true;
            app.save();
        } else if app.settings.watch && !app.settings.early && !autostart::standard_is_set() {
            // The Run entry was removed elsewhere: respect that.
            app.settings.watch = false;
            app.save();
        }
        // Asked once, the first time the app is opened by hand: that is before
        // the first watched sign-in, when the answer matters most.
        app.ask_early = live.is_none() && app.settings.watch && !app.settings.early && !app.settings.asked_early;
        if let Some(handle) = live {
            app.live = Some(handle);
        } else {
            let all = history::load();
            if let Some((last, earlier)) = all.split_last() {
                app.report = Some((last.clone(), history::recent_totals(earlier)));
            } else {
                let slot = app.configured.clone();
                let repaint = ctx.clone();
                std::thread::spawn(move || {
                    win::com_init();
                    let mut items = crate::startup::gather();
                    items.retain(|i| i.kind() != Kind::Service);
                    *slot.lock().unwrap() = Some(items);
                    repaint.request_repaint();
                });
            }
        }
        app
    }

    /// Saves settings, except in screenshot mode.
    fn save(&self) {
        if self.shots.is_none() {
            crate::settings::save(&self.settings);
        }
    }

    fn view(&self) -> Option<View> {
        if let Some(v) = &self.fake {
            return Some(v.clone());
        }
        if let Some(h) = &self.live {
            let s = h.shared.lock().unwrap();
            return Some(View {
                record: s.record.clone(),
                totals: history::recent_totals(&s.earlier),
                metrics: Some(s.metrics),
                done: s.done,
                listed: s.listed,
                holding: s.holding.clone(),
            });
        }
        self.report.as_ref().map(|(record, totals)| View {
            record: record.clone(),
            totals: totals.clone(),
            metrics: None,
            done: true,
            listed: true,
            holding: None,
        })
    }

    fn say(&mut self, ctx: &egui::Context, text: impl Into<String>, tone: Tone) {
        self.note = Some((text.into(), tone, ctx.input(|i| i.time)));
    }

    /// A line for the collector's diagnostics log.
    fn log_event(&self, text: &str) {
        if let Some(h) = &self.live {
            h.shared.lock().unwrap().events.push(text.to_owned());
        }
    }

    /// The full window lists item names, which may need the East Asian
    /// fonts. They are some 50 MB to read, enough to count as a busy disk and
    /// push "usable" back, so they wait until the timing is over.
    fn load_wide_fonts_when_free(&mut self, ctx: &egui::Context) {
        if self.wide_fonts {
            return;
        }
        if self.live.as_ref().is_some_and(|h| !h.shared.lock().unwrap().done) {
            return;
        }
        self.wide_fonts = true;
        theme::install_fonts(ctx, true, i18n::current());
        self.log_event("wide fonts loaded");
    }

    /// Switches the display language and remembers the choice.
    fn set_language(&mut self, lang: Lang, ctx: &egui::Context) {
        i18n::set_current(lang);
        self.feedback.set_texts(lang.feedback_texts());
        theme::install_fonts(ctx, self.wide_fonts, lang);
        self.settings.language = Some(lang);
        self.save();
    }

    // ------------------------------------------------------------ scenes

    /// Puts the app into made-up state number `scene` (0-based) for a Store
    /// screenshot. Fill the window with believable content; start nothing
    /// real.
    fn show_scene(&mut self, scene: usize) {
        let totals = vec![44_000, 41_000, 47_000, 39_000, 52_000, 43_000, 45_000, 40_000, 46_000, 42_000];
        self.options = false;
        self.open_row = None;
        self.show_services = false;
        self.settings.delayed.clear();
        self.note = None;
        match scene {
            0 => {
                let record = demo_record(Some(23_000));
                self.fake = Some(View {
                    record,
                    totals,
                    metrics: Some(Metrics { cpu: 71.0, mem: 46.0, disk: 38.0 * 1_048_576.0, elapsed_ms: 23_000, eta_ms: Some(21_000) }),
                    done: false,
                    listed: true,
                    holding: None,
                });
                self.tab = Tab::Items;
            }
            1 => {
                self.fake = Some(View { record: demo_record(None), totals, metrics: None, done: true, listed: true, holding: None });
                self.tab = Tab::Timeline;
            }
            2 => {
                self.fake = Some(View { record: demo_record(None), totals, metrics: None, done: true, listed: true, holding: None });
                self.tab = Tab::Cost;
            }
            _ => {
                let record = demo_record(None);
                if let Some(r) = record.items.iter().find(|r| r.item.name == "Spotify") {
                    self.settings.delayed.push(r.item.clone());
                }
                self.open_row = record.items.iter().find(|r| r.item.name == "Teams").map(|r| r.item.id.clone());
                self.fake = Some(View { record, totals, metrics: None, done: true, listed: true, holding: None });
                self.tab = Tab::Items;
            }
        }
    }

    // ------------------------------------------------------------ actions

    fn act(&mut self, ctx: &egui::Context, action: Action) {
        if self.shots.is_some() {
            return;
        }
        let live_running = self.live.as_ref().is_some_and(|h| !h.shared.lock().unwrap().done);
        match action {
            Action::End(item) => {
                if let (true, Some(h)) = (live_running, &self.live) {
                    h.send(monitor::Request::End(item.id.clone()));
                } else {
                    let (found, ended) = monitor::end_item(&item);
                    let (text, tone) = if ended > 0 {
                        (fill(t().ended, &[("name", &item.name)]), Tone::Success)
                    } else if found > 0 {
                        (fill(t().wont_end, &[("name", &item.name)]), Tone::Error)
                    } else {
                        (fill(t().not_running, &[("name", &item.name)]), Tone::Neutral)
                    };
                    self.say(ctx, text, tone);
                }
            }
            Action::EndWhenSeen(item) => {
                if let Some(h) = &self.live {
                    h.send(monitor::Request::EndWhenSeen(item.id.clone()));
                }
            }
            Action::TurnOff(item) => {
                if crate::startup::set_enabled(&item, false) {
                    self.say(ctx, fill(t().wont_start, &[("name", &item.name)]), Tone::Success);
                    self.settings.turned_off.retain(|i| i.id != item.id);
                    self.settings.turned_off.push(item);
                    self.save();
                } else {
                    self.say(ctx, fill(t().turn_off_failed, &[("name", &item.name)]), Tone::Error);
                }
            }
            Action::Delay(item) => {
                if crate::startup::set_enabled(&item, false) {
                    self.say(ctx, fill(t().held_ok, &[("name", &item.name)]), Tone::Success);
                    self.settings.delayed.retain(|i| i.id != item.id);
                    self.settings.delayed.push(item);
                    self.save();
                } else {
                    self.say(ctx, fill(t().hold_failed, &[("name", &item.name)]), Tone::Error);
                }
            }
            Action::Undelay(item) => {
                crate::startup::set_enabled(&item, true);
                self.settings.delayed.retain(|i| i.id != item.id);
                self.save();
                self.say(ctx, fill(t().starts_again, &[("name", &item.name)]), Tone::Success);
            }
            Action::TurnOn(item) => {
                crate::startup::set_enabled(&item, true);
                self.settings.turned_off.retain(|i| i.id != item.id);
                self.save();
                self.say(ctx, fill(t().starts_again, &[("name", &item.name)]), Tone::Success);
            }
        }
    }

    fn set_watch(&mut self, ctx: &egui::Context, on: bool) {
        if self.shots.is_some() {
            self.settings.watch = on;
            return;
        }
        if on {
            if !self.settings.early {
                autostart::set_standard(true);
            }
            self.settings.watch = true;
            self.say(ctx, fill(t().will_watch, &[("app", crate::brand::NAME)]), Tone::Success);
        } else {
            if self.settings.early {
                match autostart::disable_early() {
                    Ok(()) => self.settings.early = false,
                    Err(e) => {
                        self.say(ctx, e, Tone::Error);
                        return;
                    }
                }
            }
            autostart::set_standard(false);
            self.settings.watch = false;
            // Held-back items rely on the app to start them.
            let n = self.settings.delayed.len();
            for item in std::mem::take(&mut self.settings.delayed) {
                crate::startup::set_enabled(&item, true);
            }
            let text = if n > 0 {
                t().stopped_held.to_owned()
            } else {
                t().stopped_plain.to_owned()
            };
            self.say(ctx, text, Tone::Neutral);
        }
        self.save();
    }

    fn set_early(&mut self, ctx: &egui::Context, on: bool) {
        if self.shots.is_some() {
            self.settings.early = on;
            return;
        }
        let result = if on { autostart::enable_early() } else { autostart::disable_early() };
        match result {
            Ok(()) => {
                self.settings.early = on;
                if on {
                    self.settings.watch = true;
                }
                self.save();
                let text = if on {
                    fill(t().early_on, &[("app", crate::brand::NAME)])
                } else {
                    fill(t().early_off, &[("app", crate::brand::NAME)])
                };
                self.say(ctx, text, Tone::Success);
            }
            Err(e) => self.say(ctx, e, Tone::Error),
        }
    }

    /// "Pause the rest", or how a pause in progress stands with a way to end it.
    fn pause_row(&mut self, ui: &mut egui::Ui, view: &View, p: Palette) {
        let now_ms = view.metrics.map(|m| m.elapsed_ms).unwrap_or(0);
        match self.pause.clone() {
            Some(pause) => {
                ui.horizontal(|ui| {
                    let left = history::fmt_secs(pause.until_ms.saturating_sub(now_ms).div_ceil(1000) * 1000);
                    let what = paused_text(pause.items.len());
                    ui.label(RichText::new(what).font(theme::strong()).color(p.text));
                    ui.label(RichText::new(fill(t().time_left, &[("time", &left)])).color(p.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(theme::secondary_button(p, t().resume_now))
                            .on_hover_text(t().resume_hint)
                            .clicked()
                        {
                            self.send_pause(false);
                        }
                    });
                });
            }
            None if !view.done => {
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::secondary_button(p, t().pause_rest))
                        .on_hover_text(fill(t().pause_hint, &[("n", &(crate::pause::PAUSE_MS / 60_000).to_string())]))
                        .clicked()
                    {
                        self.send_pause(true);
                    }
                    ui.label(RichText::new(t().enough).font(theme::small()).color(p.muted));
                });
            }
            None => {}
        }
    }

    fn send_pause(&mut self, pause: bool) {
        if let Some(h) = &self.live {
            h.send(if pause { monitor::Request::Pause } else { monitor::Request::Resume });
            h.shared.lock().unwrap().events.push(if pause { "pause pressed" } else { "resume pressed" }.to_owned());
        }
    }

    // ------------------------------------------------------------ full window

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let p = theme::palette(&ctx);
        self.keys(&ctx);
        if let Some(h) = &self.live {
            if let Some(n) = h.shared.lock().unwrap().note.take() {
                self.note = Some((n, Tone::Neutral, ctx.input(|i| i.time)));
            }
        }
        let view = self.view();
        match &view {
            Some(v) => self.summary_card(ui, v, p),
            None => self.empty_card(ui, p),
        }
        ui.add_space(4.0);

        if self.options {
            self.options_card(ui, p);
            self.note_line(ui, p);
            return;
        }
        if self.ask_early {
            self.early_card(ui, p);
            self.note_line(ui, p);
            return;
        }
        let Some(view) = view else {
            self.configured_card(ui, p);
            self.note_line(ui, p);
            return;
        };

        let labels: Vec<&str> = TABS.iter().map(|tab| tab_label(*tab)).collect();
        let selected = TABS.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        if let Some(i) = theme::segmented(ui, egui::Id::new("tabs"), &labels, selected, p) {
            self.tab = TABS[i];
        }
        ui.add_space(4.0);
        let note_h = if self.note.is_some() { 36.0 } else { 0.0 };
        let height = (ui.available_height() - note_h - 26.0).max(120.0);
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(height)
                .show(ui, |ui| match self.tab {
                    Tab::Items => self.items_tab(ui, &view, p),
                    Tab::Timeline => self.timeline_tab(ui, &view, p),
                    Tab::Cost => self.cost_tab(ui, &view, p),
                });
        });
        self.note_line(ui, p);
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let (escape, tab) = ctx.input(|i| {
            let tab = if i.modifiers.ctrl {
                [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3]
                    .iter()
                    .position(|k| i.key_pressed(*k))
            } else {
                None
            };
            (i.key_pressed(egui::Key::Escape), tab)
        });
        if escape {
            if self.options {
                self.options = false;
            } else {
                self.open_row = None;
            }
        }
        if let Some(t) = tab {
            self.tab = TABS[t];
            self.options = false;
        }
    }

    fn note_line(&mut self, ui: &mut egui::Ui, p: Palette) {
        let now = ui.input(|i| i.time);
        if let Some((text, tone, at)) = self.note.clone() {
            if now - at > 6.0 {
                self.note = None;
                return;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            ui.add_space(4.0);
            let icon = if tone == Tone::Error { Icon::Info } else { Icon::Check };
            let (fg, _) = theme::tone_colors(p, tone);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                theme::paint_icon(ui.painter(), r.center(), icon, fg);
                ui.label(RichText::new(text).color(if tone == Tone::Neutral { p.text } else { fg }));
            });
        }
    }

    fn header_options(&mut self, ui: &mut egui::Ui, p: Palette) {
        let r = theme::icon_button(ui, Icon::Options, p).on_hover_text(t().options);
        if r.clicked() {
            self.options = !self.options;
        }
    }

    fn summary_card(&mut self, ui: &mut egui::Ui, view: &View, p: Palette) {
        let live = !view.done;
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let label = if live { t().starting_up_for } else { t().usable_after };
                    theme::section_label(ui, label, p);
                    let number = if live {
                        fmt_clock(view.metrics.map(|m| m.elapsed_ms).unwrap_or(0))
                    } else {
                        history::fmt_secs(view.record.usable_ms)
                    };
                    ui.label(RichText::new(number).font(theme::hero()).color(p.text));
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    self.header_options(ui, p);
                    if live {
                        theme::live_pill(ui, t().starting_up, Tone::Accent, true, p);
                    } else if self.live.is_some() || self.fake.is_some() {
                        theme::live_pill(ui, t().ready, Tone::Success, false, p);
                    } else {
                        theme::tone_pill(ui, t().last_signin, Tone::Neutral, p);
                    }
                });
            });

            if live {
                let m = view.metrics.unwrap_or_default();
                ui.add_space(6.0);
                split_progress(ui, view, 92.0, 8.0, p);
                ui.add_space(2.0);
                ui.label(RichText::new(eta_text(m.eta_ms, view.holding.as_deref())).color(p.muted));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let gap = 24.0;
                    let w = (ui.available_width() - gap * 2.0) / 3.0;
                    ui.spacing_mut().item_spacing.x = gap;
                    theme::meter(ui, t().cpu, &format!("{:.0}%", m.cpu), m.cpu / 100.0, w, p);
                    theme::meter(ui, t().memory, &format!("{:.0}%", m.mem), m.mem / 100.0, w, p);
                    let disk_mb = m.disk / 1_048_576.0;
                    theme::meter(ui, t().disk, &format!("{}/s", history::fmt_bytes(m.disk as u64)), (disk_mb / 100.0) as f32, w, p);
                });
                ui.add_space(8.0);
                self.pause_row(ui, view, p);
            } else {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        match comparison(view.record.usable_ms, &view.totals) {
                            Some((text, tone)) => {
                                let (fg, _) = theme::tone_colors(p, tone);
                                ui.label(RichText::new(text).font(theme::strong()).color(if tone == Tone::Neutral { p.text } else { fg }));
                            }
                            None => {
                                ui.label(RichText::new(t().first_watched).font(theme::strong()).color(p.text));
                            }
                        }
                        ui.label(RichText::new(when_line(&view.record)).font(theme::small()).color(p.muted));
                        if let Some(at) = view.record.paused_ms {
                            ui.label(
                                RichText::new(fill(t().paused_at, &[("time", &fmt_clock(at))]))
                                .font(theme::small())
                                .color(p.muted),
                            );
                        }
                    });
                    if !view.totals.is_empty() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut values = view.totals.clone();
                            values.push(view.record.usable_ms);
                            theme::boot_bars(ui, &values, history::median(&view.totals), vec2(150.0, 40.0), p)
                                .on_hover_text(t().boots_hint);
                        });
                    }
                });
                if self.pause.is_some() {
                    ui.add_space(6.0);
                    self.pause_row(ui, view, p);
                }
            }
        });
    }

    fn empty_card(&mut self, ui: &mut egui::Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(132.0, 112.0), Sense::hover());
                theme::paint_startup_motif(ui.painter(), r.center(), p);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t().no_signins).font(theme::title()).color(p.text));
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| self.header_options(ui, p));
                    });
                    ui.label(
                        RichText::new(t().no_signins_body).color(p.muted),
                    );
                    ui.add_space(6.0);
                    if self.settings.watch {
                        theme::tone_pill(ui, t().watching_next, Tone::Success, p);
                    } else if ui.add(theme::primary_button(p, t().watch_next, true, 220.0)).clicked() {
                        self.set_watch(&ctx, true);
                    }
                });
            });
        });
    }

    fn configured_card(&mut self, ui: &mut egui::Ui, p: Palette) {
        let items = self.configured.lock().unwrap().clone();
        let height = (ui.available_height() - 40.0).max(120.0);
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match items {
                None => {
                    theme::section_label(ui, t().set_to_start, p);
                    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    theme::progress_track(ui.painter(), bar, None, ui.input(|i| i.time), p);
                    ui.ctx().request_repaint();
                }
                Some(items) => {
                    theme::section_label(ui, &format!("{} · {}", t().set_to_start, items.len()), p);
                    egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(height).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for item in items {
                            let rec = ItemRecord::new(item);
                            self.item_row(ui, &rec, None, p);
                        }
                        self.held_sections(ui, p);
                    });
                }
            }
        });
    }

    /// The first-launch question: watch from the first second of sign-in?
    fn early_card(&mut self, ui: &mut egui::Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section_label(ui, t().before_next, p);
            ui.add_space(2.0);
            ui.label(RichText::new(t().watch_first).font(theme::title()).color(p.text));
            ui.add_space(4.0);
            for text in [
                fill(t().early_why, &[("app", crate::brand::NAME)]),
                t().early_how.to_owned(),
                if autostart::early_needs_admin() { t().early_admin.to_owned() } else { t().early_noadmin.to_owned() },
            ] {
                ui.add(egui::Label::new(RichText::new(text).font(theme::body()).color(p.muted)).wrap());
                ui.add_space(4.0);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(theme::primary_button(p, t().start_earlier, true, 150.0)).clicked() {
                    self.set_early(&ctx, true);
                    // Approval refused: leave the question up with the reason.
                    if self.settings.early {
                        self.answer_early();
                    }
                }
                if ui.add(theme::secondary_button(p, t().not_now)).clicked() {
                    self.answer_early();
                }
            });
        });
    }

    fn answer_early(&mut self) {
        self.ask_early = false;
        self.settings.asked_early = true;
        self.save();
    }

    fn options_card(&mut self, ui: &mut egui::Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        theme::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section_label(ui, t().options, p);
            ui.add_space(2.0);
            let mut watch = self.settings.watch;
            if theme::checkbox(ui, &mut watch, t().watch_every).changed() {
                self.set_watch(&ctx, watch);
            }
            let mut early = self.settings.early;
            if theme::checkbox(ui, &mut early, t().start_earlier).changed() {
                self.set_early(&ctx, early);
            }
            // Indented under the checkbox label. A frame, not a horizontal
            // row: a row never wraps, and the text ran out of the card.
            egui::Frame::new().inner_margin(egui::Margin { left: 26, right: 0, top: 0, bottom: 0 }).show(ui, |ui| {
                ui.add(egui::Label::new(
                    RichText::new(if autostart::early_needs_admin() { t().early_hint_admin } else { t().early_hint })
                    .font(theme::small())
                    .color(p.muted),
                ).wrap());
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(theme::secondary_button(p, t().done)).clicked() {
                    self.options = false;
                }
                if ui
                    .add(theme::secondary_button(p, t().copy_diag))
                    .on_hover_text(t().copy_diag_hint)
                    .clicked()
                {
                    let live = self.live.as_ref().map(|h| h.shared.lock().unwrap().record.clone());
                    let text = crate::diag::report(&self.version, &self.settings, live.as_ref());
                    ctx.copy_text(text);
                    self.say(&ctx, t().diag_copied, Tone::Success);
                }
            });
        });
    }

    // ------------------------------------------------------------ tabs

    fn items_tab(&mut self, ui: &mut egui::Ui, view: &View, p: Palette) {
        if !view.listed {
            theme::section_label(ui, t().reading_list, p);
            return;
        }
        let mut apps: Vec<&ItemRecord> = view
            .record
            .items
            .iter()
            .filter(|r| r.item.kind() != Kind::Service && r.status != Status::Delayed)
            .collect();
        apps.sort_by_key(|r| (r.start_ms.is_none(), r.start_ms, r.item.name.to_lowercase()));
        theme::section_label(ui, &format!("{} · {}", t().apps_and_tasks, apps.len()), p);
        ui.spacing_mut().item_spacing.y = 2.0;
        let mode = Some((view.record.mode, view.record.watch_from_ms, !view.done));
        for r in apps {
            self.item_row(ui, r, mode, p);
        }

        let services: Vec<&ItemRecord> = view.record.items.iter().filter(|r| r.item.kind() == Kind::Service).collect();
        if !services.is_empty() {
            ui.add_space(8.0);
            let before = services.iter().filter(|r| r.before_sign_in).count();
            let label = fill(t().services_head, &[("n", &services.len().to_string()), ("b", &before.to_string())]);
            if disclosure(ui, &label, self.show_services, p).clicked() {
                self.show_services = !self.show_services;
            }
            if self.show_services {
                let mut services = services;
                services.sort_by_key(|r| (r.before_sign_in, r.start_ms.is_none(), r.start_ms));
                for r in services {
                    self.item_row(ui, r, mode, p);
                }
            }
        }
        self.held_sections(ui, p);
    }

    /// Items the app holds back or has turned off, with the way back.
    fn held_sections(&mut self, ui: &mut egui::Ui, p: Palette) {
        let ctx = ui.ctx().clone();
        for (title, list, held) in [
            (t().held_title.to_owned(), self.settings.delayed.clone(), true),
            (fill(t().turned_off_by, &[("app", crate::brand::NAME)]), self.settings.turned_off.clone(), false),
        ] {
            if list.is_empty() {
                continue;
            }
            ui.add_space(10.0);
            theme::section_label(ui, &format!("{title} · {}", list.len()), p);
            for item in list {
                let w = ui.available_width();
                let (rect, _) = ui.allocate_exact_size(vec2(w, theme::ROW_HEIGHT), Sense::hover());
                let tone = if held { Tone::Accent } else { Tone::Neutral };
                theme::icon_tile(ui.painter(), pos2(rect.left() + 19.0, rect.center().y), Icon::App, tone, p);
                let text_w = w - 48.0 - 170.0;
                let name = theme::truncated(ui.painter(), &item.name, theme::strong(), p.text, text_w);
                ui.painter().galley(pos2(rect.left() + 46.0, rect.top() + 7.0), name, p.text);
                let sub = if held { t().held_sub } else { t().off_sub };
                let sub = theme::truncated(ui.painter(), sub, theme::small(), p.muted, text_w);
                ui.painter().galley(pos2(rect.left() + 46.0, rect.top() + 27.0), sub, p.muted);
                let button = Rect::from_min_size(pos2(rect.right() - 168.0, rect.center().y - 16.0), vec2(164.0, 32.0));
                let label = if held { t().start_at_signin } else { t().turn_back_on };
                if ui.put(button, theme::secondary_button(p, label)).clicked() {
                    let a = if held { Action::Undelay(item.clone()) } else { Action::TurnOn(item.clone()) };
                    self.act(&ctx, a);
                }
            }
        }
    }

    /// One row of the startup list. `mode` is (mode, watch start, live) for
    /// a watched boot, `None` for the plain configured list.
    fn item_row(&mut self, ui: &mut egui::Ui, r: &ItemRecord, mode: Option<(Mode, u64, bool)>, p: Palette) {
        let ctx = ui.ctx().clone();
        let w = ui.available_width();
        // Painted last, behind the row and its open actions together.
        let background = ui.painter().add(egui::Shape::Noop);
        let (rect, response) = ui.allocate_exact_size(vec2(w, theme::ROW_HEIGHT), Sense::click());
        let open = self.open_row.as_deref() == Some(r.item.id.as_str());
        if response.hovered() && !open {
            ui.painter().set(
                background,
                egui::Shape::rect_filled(rect.expand2(vec2(6.0, 0.0)), theme::CONTROL_RADIUS, p.hover),
            );
        }
        let paused = self.pause.as_ref().is_some_and(|x| x.items.contains(&r.item.id));
        let (label, tone) = if paused { (t().paused, Tone::Accent) } else { status_label(r) };
        let icon = match r.item.kind() {
            Kind::App => Icon::App,
            Kind::Task => Icon::Clock,
            Kind::Service => Icon::Service,
        };
        let tile_tone = match (mode, r.status) {
            (None, _) => Tone::Neutral,
            (_, Status::Starting) => Tone::Accent,
            (_, Status::Started) => Tone::Success,
            (_, Status::NotSeen) => Tone::Warn,
            _ => Tone::Neutral,
        };
        theme::icon_tile(ui.painter(), pos2(rect.left() + 19.0, rect.center().y), icon, tile_tone, p);

        // Status pill, right-aligned.
        let pill_w = if mode.is_some() {
            theme::paint_tone_pill(ui.painter(), rect.right_center(), label, tone, p)
        } else {
            0.0
        };
        let text_w = (w - 46.0 - pill_w - 16.0).max(40.0);
        let own = r.item.is_self();
        // Services sit under their own heading: only tasks need the tag.
        let system = !own && r.item.kind() != Kind::Service && r.item.runs_as_system();
        let tag = if own { t().this_app } else { t().system };
        let tag_w = if own || system {
            ui.painter().layout_no_wrap(tag.to_owned(), theme::small(), p.muted).size().x + 14.0
        } else {
            0.0
        };
        let name = theme::truncated(ui.painter(), &r.item.name, theme::strong(), p.text, text_w - tag_w);
        let name_w = name.size().x;
        ui.painter().galley(pos2(rect.left() + 46.0, rect.top() + 6.0), name, p.text);
        if own || system {
            // "This app", so it is not mistaken for someone else's startup
            // item; "System" for what runs as Windows or administrator.
            ui.painter().text(
                pos2(rect.left() + 46.0 + name_w + 8.0, rect.top() + 8.0),
                egui::Align2::LEFT_TOP,
                tag,
                theme::small(),
                if own { p.accent_text } else { p.muted },
            );
        }
        let sub = match mode {
            Some((m, from, live)) => describe(r, m, from, live),
            None => r.item.origin().to_owned(),
        };
        let sub = theme::truncated(ui.painter(), &sub, theme::small(), p.muted, text_w);
        ui.painter().galley(pos2(rect.left() + 46.0, rect.top() + 27.0), sub, p.muted);
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.open_row = if open { None } else { Some(r.item.id.clone()) };
        }
        if !open {
            return;
        }

        // Actions for the open row.
        let live = mode.is_some_and(|m| m.2);
        let early = mode.is_some_and(|m| m.0 == Mode::Early);
        let actions = egui::Frame::new()
            .inner_margin(egui::Margin { left: 46, right: 0, top: 0, bottom: 10 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let detail = if r.item.kind() == Kind::Service {
                    if r.item.about.is_empty() { r.item.origin().to_owned() } else { r.item.about.clone() }
                } else {
                    r.item.command.clone()
                };
                if !detail.is_empty() {
                    ui.label(RichText::new(detail).font(theme::small()).color(p.text));
                }
                if r.item.kind() == Kind::Service {
                    ui.label(RichText::new(t().services_readonly).font(theme::small()).color(p.muted));
                    return;
                }
                if own {
                    // Ending, holding back or turning off its own entry
                    // would break it; the option does the job properly.
                    ui.add(
                        egui::Label::new(
                            RichText::new(fill(
                                t().is_itself,
                                &[("app", crate::brand::NAME), ("a", t().watch_every), ("b", t().options)],
                            ))
                            .font(theme::small())
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                    ui.add_space(2.0);
                    if ui.add(theme::secondary_button(p, t().open_options)).clicked() {
                        self.options = true;
                    }
                    return;
                }
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    let running = matches!(r.status, Status::Starting | Status::Started) || !live;
                    if r.item.exe.is_some() && running && ui.add(theme::secondary_button(p, t().end_now)).clicked() {
                        self.act(&ctx, Action::End(r.item.clone()));
                    }
                    if live && early && r.status == Status::Waiting && r.item.exe.is_some()
                        && ui.add(theme::secondary_button(p, t().end_when_starts)).clicked()
                    {
                        self.act(&ctx, Action::EndWhenSeen(r.item.clone()));
                    }
                    if r.item.can_disable() {
                        if ui.add(theme::secondary_button(p, t().start_when_ready)).clicked() {
                            self.act(&ctx, Action::Delay(r.item.clone()));
                        }
                        if ui.add(theme::secondary_button(p, t().turn_off_signin)).clicked() {
                            self.act(&ctx, Action::TurnOff(r.item.clone()));
                        }
                    }
                });
                if !r.item.can_disable() {
                    let why = match r.item.source {
                        Source::Task { .. } => t().only_end_task,
                        _ => t().only_end_all,
                    };
                    ui.label(RichText::new(why).font(theme::small()).color(p.muted));
                }
            });
        let whole = rect.union(actions.response.rect).expand2(vec2(6.0, 0.0));
        ui.painter().set(background, egui::Shape::rect_filled(whole, theme::CONTROL_RADIUS, p.hover));
        ui.add_space(4.0);
    }

    fn timeline_tab(&mut self, ui: &mut egui::Ui, view: &View, p: Palette) {
        let rec = &view.record;
        if rec.mode == Mode::Standard && rec.watch_from_ms > 2_000 {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                theme::paint_icon(ui.painter(), r.center(), Icon::Info, p.muted);
                ui.label(
                    RichText::new(fill(
                        t().opened_after,
                        &[("app", crate::brand::NAME), ("time", &history::fmt_secs(rec.watch_from_ms))],
                    ))
                    .font(theme::small())
                    .color(p.muted),
                );
            });
            ui.horizontal(|ui| {
                ui.add_space(26.0);
                if theme::text_link(ui, t().start_earlier_see, p).clicked() {
                    self.options = true;
                }
            });
            ui.add_space(8.0);
        }
        let now = view.metrics.filter(|_| !view.done).map(|m| m.elapsed_ms);
        let mut spans: Vec<theme::Span> = rec
            .items
            .iter()
            .filter(|r| r.item.kind() != Kind::Service || (r.start_ms.is_some() && !r.before_sign_in))
            .filter_map(|r| {
                let start = r.start_ms?;
                let end = match r.status {
                    Status::Starting => now.unwrap_or(start),
                    _ => r.ready_ms.unwrap_or(start),
                };
                let tone = match r.status {
                    Status::Starting => Tone::Warn,
                    Status::Ended => Tone::Neutral,
                    _ => Tone::Accent,
                };
                Some(theme::Span { label: r.item.name.clone(), start_ms: start, end_ms: end.max(start), tone, estimated: r.estimated })
            })
            .collect();
        spans.sort_by_key(|s| s.start_ms);
        if spans.is_empty() {
            theme::section_label(ui, t().nothing_started, p);
            return;
        }
        let usable = view.done.then_some(rec.usable_ms);
        theme::timeline(ui, &spans, usable, now, p);
        ui.add_space(8.0);
        let legend = if view.done { t().legend_done } else { t().legend_live };
        ui.label(RichText::new(legend).font(theme::small()).color(p.muted));
    }

    fn cost_tab(&mut self, ui: &mut egui::Ui, view: &View, p: Palette) {
        let rec = &view.record;
        let top = history::costliest(rec, 4);
        if top.is_empty() {
            theme::section_label(ui, t().nothing_measured, p);
            return;
        }
        ui.spacing_mut().item_spacing.y = 4.0;
        theme::section_label(ui, t().most_cpu, p);
        let max = top.first().map(|r| r.cpu_ms).unwrap_or(1).max(1);
        for r in &top {
            cost_row(
                ui,
                &fill(t().cost_you, &[("name", &r.item.name), ("time", &history::fmt_cpu(r.cpu_ms))]),
                &fill(t().read_written, &[("size", &history::fmt_bytes(r.io_bytes))]),
                r.cpu_ms as f32 / max as f32,
                Tone::Accent,
                p,
            );
        }

        let mut slow: Vec<(&ItemRecord, u64)> = rec
            .items
            .iter()
            // The app is busy for as long as it watches: not a slow starter.
            .filter(|r| r.item.kind() != Kind::Service && !r.item.is_self())
            .filter_map(|r| Some((r, r.ready_ms?.saturating_sub(r.start_ms?))))
            .filter(|(_, d)| *d > 0)
            .collect();
        slow.sort_by(|a, b| b.1.cmp(&a.1));
        slow.truncate(3);
        if !slow.is_empty() {
            ui.add_space(4.0);
            theme::section_label(ui, t().slowest, p);
            let max = slow[0].1.max(1);
            for (r, d) in slow {
                let template = if r.estimated { t().from_to_est } else { t().from_to };
                cost_row(
                    ui,
                    &fill(t().took, &[("name", &r.item.name), ("time", &history::fmt_secs(d))]),
                    &fill(
                        template,
                        &[("a", &history::fmt_secs(r.start_ms.unwrap_or(0))), ("b", &history::fmt_secs(r.ready_ms.unwrap_or(0)))],
                    ),
                    d as f32 / max as f32,
                    Tone::Warn,
                    p,
                );
            }
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui.ctx());
        // One row when it fits; otherwise the language picker, feedback link
        // and version drop to a second row (long translations).
        let width_of = |ui: &egui::Ui, text: &str| {
            ui.painter().layout_no_wrap(text.to_owned(), theme::small(), p.muted).size().x
        };
        let needed = 28.0 + width_of(ui, t().auto_update) + 120.0 + 16.0 + width_of(ui, i18n::current().feedback_texts().link) + 60.0 + 40.0;
        let two_rows = needed > ui.available_width();
        if two_rows {
            ui.vertical(|ui| {
                ui.horizontal(|ui| self.footer_update(ui, p));
                ui.horizontal(|ui| self.footer_right(ui, p));
            });
        } else {
            ui.horizontal(|ui| {
                self.footer_update(ui, p);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.footer_right(ui, p));
            });
        }
    }

    fn footer_update(&mut self, ui: &mut egui::Ui, p: Palette) {
        let mut auto_update = self.settings.auto_update;
        let label = egui::RichText::new(t().auto_update).font(theme::small()).color(p.muted);
        if theme::checkbox(ui, &mut auto_update, label)
            .on_hover_text(t().auto_update_hint)
            .changed()
        {
            self.settings.auto_update = auto_update;
            self.save();
        }
    }

    /// Version, feedback link and language picker, right to left.
    fn footer_right(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.label(
            egui::RichText::new(format!("v{}", self.version))
                .font(theme::small())
                .color(p.muted),
        );
        ui.add_space(8.0);
        self.feedback.link(ui);
        ui.add_space(8.0);
        let mut chosen = i18n::current();
        egui::ComboBox::from_id_salt("language")
            .selected_text(RichText::new(chosen.name()).font(theme::small()))
            .width(120.0)
            .show_ui(ui, |ui| {
                for lang in Lang::ALL {
                    ui.selectable_value(&mut chosen, lang, lang.name());
                }
            })
            .response
            .on_hover_text(t().language);
        if chosen != i18n::current() {
            self.set_language(chosen, ui.ctx());
        }
    }}

/// A line of the cost list: what it cost on the left, a bar on the right,
/// the detail under it.
fn cost_row(ui: &mut egui::Ui, title: &str, sub: &str, fraction: f32, tone: Tone, p: Palette) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 42.0), Sense::hover());
    let bar_w = (w * 0.32).min(180.0);
    let text_w = w - bar_w - 16.0;
    let painter = ui.painter();
    let t = theme::truncated(painter, title, theme::strong(), p.text, text_w);
    painter.galley(pos2(rect.left(), rect.top() + 2.0), t, p.text);
    let s = theme::truncated(painter, sub, theme::small(), p.muted, text_w);
    painter.galley(pos2(rect.left(), rect.top() + 22.0), s, p.muted);
    let bar = Rect::from_min_size(pos2(rect.right() - bar_w, rect.top() + 10.0), vec2(bar_w, 6.0));
    theme::paint_share_bar(painter, bar, fraction, tone, p);
}

/// A clickable section heading with a chevron.
fn disclosure(ui: &mut egui::Ui, text: &str, open: bool, p: Palette) -> egui::Response {
    let w = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let icon = if open { Icon::ChevronDown } else { Icon::ChevronRight };
    let color = if response.hovered() { p.text } else { p.muted };
    theme::paint_icon(ui.painter(), pos2(rect.left() + 6.0, rect.center().y), icon, color);
    let g = theme::truncated(ui.painter(), text, egui::FontId::new(theme::SMALL_SIZE, theme::semibold()), color, w - 24.0);
    ui.painter().galley(pos2(rect.left() + 18.0, rect.center().y - g.size().y / 2.0), g, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One progress row each for what runs as the user and what runs as
/// Windows or administrator: a label `label_w` wide, a bar, and the count.
fn split_progress(ui: &mut egui::Ui, view: &View, label_w: f32, bar_h: f32, p: Palette) {
    if !view.listed {
        ui.label(RichText::new(t().reading_list).font(theme::strong()).color(p.text));
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), bar_h), Sense::hover());
        theme::progress_track(ui.painter(), bar, None, ui.input(|i| i.time), p);
        return;
    }
    let (yours, system) = view.record.progress_split();
    // A long translation of the label widens its column rather than running
    // into the bar (up to half the row).
    let widest = [t().your_apps, t().system]
        .iter()
        .map(|l| ui.painter().layout_no_wrap((*l).to_owned(), theme::strong(), p.text).size().x)
        .fold(0.0_f32, f32::max);
    let label_w = label_w.max((widest + 10.0).min(ui.available_width() * 0.5));
    let rows = [
        (t().your_apps, yours, t().your_apps_hint),
        (t().system, system, t().system_hint),
    ];
    for (label, (done, total), about) in rows {
        let count = fill(t().of, &[("a", &done.to_string()), ("b", &total.to_string())]);
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(vec2(label_w, 20.0), Sense::hover());
            ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, theme::strong(), p.text);
            resp.on_hover_text(about);
            let count_w = 64.0;
            let bar_w = (ui.available_width() - count_w).max(40.0);
            let (row, _) = ui.allocate_exact_size(vec2(bar_w, 20.0), Sense::hover());
            let bar = egui::Rect::from_center_size(row.center(), vec2(bar_w, bar_h));
            // Nothing of a kind to wait for: an empty track, not a full bar.
            let fraction = if total > 0 { Some(done as f32 / total as f32) } else { Some(0.0) };
            theme::progress_track(ui.painter(), bar, fraction, ui.input(|i| i.time), p);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(count).color(p.muted));
            });
        });
    }
}

/// Pill text and tone for a status.
fn status_label(r: &ItemRecord) -> (&'static str, Tone) {
    match r.status {
        Status::Waiting => (t().st_waiting, Tone::Neutral),
        Status::Starting => (t().st_starting, Tone::Accent),
        Status::Started if r.before_sign_in => (t().st_running, Tone::Neutral),
        Status::Started => (t().st_started, Tone::Success),
        Status::Exited if r.item.kind() == Kind::Service => (t().st_not_running, Tone::Neutral),
        Status::Exited => (t().st_ran_closed, Tone::Neutral),
        Status::NotSeen => (t().st_not_seen, Tone::Warn),
        Status::Ended => (t().st_ended, Tone::Error),
        Status::Delayed => (t().st_held, Tone::Accent),
    }
}

/// The detail line under an item's name.
fn describe(r: &ItemRecord, mode: Mode, watch_from_ms: u64, live: bool) -> String {
    let at = |ms: Option<u64>| history::fmt_secs(ms.unwrap_or(0));
    let cost = if r.cpu_ms > 0 { fill(t().d_cpu, &[("c", &history::fmt_cpu(r.cpu_ms))]) } else { String::new() };
    let start = at(r.start_ms);
    let with = |template: &str, b: &str| fill(template, &[("a", &start), ("b", b), ("cost", &cost)]);
    match r.status {
        Status::Waiting if r.item.kind() == Kind::Service => t().d_svc_waiting.to_owned(),
        Status::Waiting => t().d_waiting.to_owned(),
        Status::Starting => with(t().d_starting, ""),
        Status::Started if r.before_sign_in => t().d_running_before.to_owned(),
        Status::Started => match (r.ready_ms, r.estimated) {
            (Some(ready), false) if ready > r.start_ms.unwrap_or(0) => with(t().d_started_settled, &history::fmt_secs(ready)),
            _ => with(t().d_started, ""),
        },
        Status::Exited if r.item.kind() == Kind::Service => t().d_svc_exited.to_owned(),
        Status::Exited => with(t().d_ran, ""),
        Status::NotSeen if mode == Mode::Standard && watch_from_ms > 2_000 => {
            fill(t().d_not_seen_late, &[("app", crate::brand::NAME)])
        }
        Status::NotSeen if live => t().d_not_seen_live.to_owned(),
        Status::NotSeen => t().d_not_seen.to_owned(),
        Status::Ended => fill(t().d_ended, &[("app", crate::brand::NAME)]),
        Status::Delayed => t().held_title.to_owned(),
    }
}

/// "6 s slower than your usual 42 s", with a tone.
pub(crate) fn comparison(current_ms: u64, totals: &[u64]) -> Option<(String, Tone)> {
    let diff = history::versus_usual(current_ms, totals)?;
    let usual = history::fmt_secs(history::median(totals)?);
    let d = history::fmt_secs(diff.unsigned_abs());
    Some(if diff.unsigned_abs() < 1_500 {
        (fill(t().cmp_usual, &[("b", &usual)]), Tone::Neutral)
    } else if diff > 0 {
        (fill(t().cmp_slower, &[("a", &d), ("b", &usual)]), Tone::Warn)
    } else {
        (fill(t().cmp_faster, &[("a", &d), ("b", &usual)]), Tone::Success)
    })
}

/// The line under the progress bars: how long is left, or, once that has
/// run out, what is still being waited for.
pub(crate) fn eta_text(eta: Option<u64>, holding: Option<&str>) -> String {
    match (eta, holding) {
        (Some(ms), _) if ms >= 3_000 => fill(t().eta_left, &[("a", &history::fmt_secs(ms))]),
        (_, Some(what)) => what.to_owned(),
        _ => eta_text_alone(eta),
    }
}

fn eta_text_alone(eta: Option<u64>) -> String {
    match eta {
        None => t().eta_none.to_owned(),
        Some(ms) if ms < 3_000 => t().eta_almost.to_owned(),
        Some(ms) => fill(t().eta_left, &[("a", &history::fmt_secs(ms))]),
    }
}

/// "Apps paused: 3", or the line shown before any has been caught.
pub(crate) fn paused_text(count: usize) -> String {
    if count == 0 { t().pausing.to_owned() } else { fill(t().apps_paused, &[("n", &count.to_string())]) }
}

/// "0:32", "1:05".
pub(crate) fn fmt_clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

fn fmt_when(parts: (u16, u16, u16, u16, u16, u16)) -> String {
    let (_, month, day, dow, hour, minute) = parts;
    fill(
        t().when_fmt,
        &[
            ("wd", t().days[(dow as usize) % 7]),
            ("d", &day.to_string()),
            ("mon", t().months[(month.clamp(1, 12) - 1) as usize]),
            ("t", &format!("{hour:02}:{minute:02}")),
        ],
    )
}

fn when_line(r: &BootRecord) -> String {
    let n = r.items.iter().filter(|i| i.item.kind() != Kind::Service && i.status != Status::Delayed).count();
    let count = fill(t().apps_count, &[("n", &n.to_string())]);
    match win::local_time(r.sign_in) {
        Some(when) => format!("{} · {count}", fill(t().signed_in, &[("a", &fmt_when(when))])),
        None => count,
    }
}

/// A made-up but believable boot for the Store screenshots. With `at`, the
/// boot is still going at that many ms after sign-in.
fn demo_record(at: Option<u64>) -> BootRecord {
    // name, kind, start s, busy for s, cpu ms, io MB
    let rows: [(&str, u8, f32, f32, u64, u64); 14] = [
        ("Security notification icon", 0, 1.4, 0.8, 310, 4),
        (crate::brand::NAME, 0, 2.1, 0.6, 180, 3),
        ("OneDrive", 0, 3.0, 9.5, 4_200, 96),
        ("Realtek Audio Console", 0, 3.6, 2.2, 640, 18),
        ("Teams", 0, 5.2, 24.8, 11_240, 310),
        ("Logitech G HUB", 0, 6.0, 11.0, 5_300, 140),
        ("Dropbox", 0, 8.4, 14.0, 3_900, 205),
        ("Spotify", 0, 10.5, 9.0, 2_700, 88),
        ("Steam", 0, 12.8, 17.5, 6_100, 260),
        ("Adobe Acrobat Update", 1, 14.0, 3.0, 900, 22),
        ("Discord", 0, 19.0, 12.0, 4_800, 150),
        ("Docker Desktop", 0, 24.0, 15.0, 7_400, 330),
        ("Greenshot", 0, 31.0, 2.0, 520, 9),
        ("NVIDIA Broadcast", 1, 33.5, 4.0, 1_300, 40),
    ];
    let mut items = Vec::new();
    for (name, kind, start, busy, cpu, io) in rows {
        let id = format!("demo:{}", name.to_lowercase());
        let source = if kind == 1 {
            Source::Task { path: format!("\\{name}") }
        } else {
            Source::Run { machine: false, wow32: false, once: false, value: name.into() }
        };
        let exe = format!(r"c:\program files\{0}\{0}.exe", name.to_lowercase().replace(' ', ""));
        let item = Item {
            id,
            name: name.into(),
            source,
            command: format!("\"C:\\Program Files\\{0}\\{0}.exe\" --background", name.replace(' ', "")),
            exe: Some(exe),
            about: String::new(),
            as_system: kind == 1,
        };
        let start_ms = (start * 1000.0) as u64;
        let ready_ms = start_ms + (busy * 1000.0) as u64;
        let mut r = ItemRecord::new(item);
        match at {
            Some(now) if start_ms > now => {}
            Some(now) if ready_ms > now => {
                r.status = Status::Starting;
                r.start_ms = Some(start_ms);
                r.cpu_ms = cpu * (now - start_ms) / (ready_ms - start_ms).max(1);
                r.io_bytes = io * 1_048_576 * (now - start_ms) / (ready_ms - start_ms).max(1);
            }
            _ => {
                r.status = Status::Started;
                r.start_ms = Some(start_ms);
                r.ready_ms = Some(ready_ms);
                r.cpu_ms = cpu;
                r.io_bytes = io * 1_048_576;
            }
        }
        items.push(r);
    }
    for (i, name) in ["Windows Audio", "Print Spooler", "Windows Search", "Cryptographic Services", "DHCP Client", "Windows Update"]
        .iter()
        .enumerate()
    {
        let mut r = ItemRecord::new(Item {
            id: format!("svc:demo{i}"),
            name: (*name).into(),
            source: Source::Service { name: format!("demo{i}"), delayed: i == 5 },
            command: String::new(),
            exe: None,
            about: String::new(),
            as_system: false,
        });
        r.status = Status::Started;
        r.before_sign_in = i < 4;
        if !r.before_sign_in {
            r.start_ms = Some(4_000 + i as u64 * 2_000);
            r.ready_ms = r.start_ms;
        }
        items.push(r);
    }
    BootRecord {
        // A Tuesday morning.
        sign_in: 1_795_507_920,
        mode: Mode::Standard,
        usable_ms: 49_000,
        watch_from_ms: 1_900,
        watched_ms: 49_000,
        items,
        paused_ms: None,
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui_root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui_root.ctx().clone();
        if let Some(scene) = self.shots.as_mut().and_then(|shots| shots.drive(&ctx, SHOT_SCENES)) {
            self.show_scene(scene);
        }
        if let Some(h) = &self.live {
            let mut s = h.shared.lock().unwrap();
            s.frames += 1;
            self.pause = s.pause.clone();
        }
        self.load_wide_fonts_when_free(&ctx);
        let p = theme::palette(&ctx);
        theme::window_mark(ui_root, &p);
        egui::Panel::bottom("footer")
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(16, 8)))
            .show(ui_root, |ui| self.footer(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::same(16)))
            .show(ui_root, |ui| self.main_ui(ui));
            let feedback_ctx = ui_root.ctx().clone();
        self.feedback.show(&feedback_ctx, &self.version, self.shots.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_dates_read_naturally() {
        assert_eq!(fmt_clock(32_400), "0:32");
        assert_eq!(fmt_clock(65_000), "1:05");
        assert_eq!(fmt_when((2026, 11, 24, 2, 8, 5)), "Tue 24 Nov at 08:05");
    }

    #[test]
    fn eta_never_guesses_on_the_first_boot() {
        assert_eq!(eta_text(None, None), "No estimate on the first watched sign-in");
        assert_eq!(eta_text(Some(1_000), None), "Almost ready");
        assert_eq!(eta_text(Some(21_000), None), "About 21 s left");
        // Past the estimate, what is being waited for says more.
        let hold = Some("Waiting for Ollama to settle");
        assert_eq!(eta_text(Some(0), hold), "Waiting for Ollama to settle");
        assert_eq!(eta_text(None, hold), "Waiting for Ollama to settle");
        assert_eq!(eta_text(Some(21_000), hold), "About 21 s left");
    }

    #[test]
    fn comparison_says_faster_or_slower() {
        let t = [40_000, 42_000, 44_000];
        assert_eq!(comparison(50_000, &t), Some(("8 s slower than your usual 42 s".to_owned(), Tone::Warn)));
        assert_eq!(comparison(30_000, &t), Some(("12 s faster than your usual 42 s".to_owned(), Tone::Success)));
        assert_eq!(comparison(42_500, &t).map(|c| c.1), Some(Tone::Neutral));
        assert_eq!(comparison(42_500, &[]), None);
    }

    #[test]
    fn standard_mode_explains_what_it_could_not_see() {
        let mut r = demo_record(None).items.remove(0);
        r.status = Status::NotSeen;
        assert!(describe(&r, Mode::Standard, 14_000, false).contains(&format!("before {} opened", crate::brand::NAME)));
        assert_eq!(describe(&r, Mode::Early, 0, false), "Did not start before the PC was ready");
        r.status = Status::Waiting;
        assert!(describe(&r, Mode::Standard, 0, true).contains("no process seen yet"));
    }

    #[test]
    fn demo_boot_is_part_way_when_asked() {
        let live = demo_record(Some(23_000));
        let (done, total) = live.progress();
        assert!(done > 0 && done < total, "{done} of {total}");
        assert!(live.items.iter().any(|r| r.status == Status::Waiting));
        assert!(live.items.iter().any(|r| r.status == Status::Starting));
    }
}
