//! GTK4 + libadwaita interface for Pickolor.

mod draw;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use self::draw::{ALPHA_PAD, RECENT_SLOTS};
use crate::color::{Color, Format, Hsv, PickerState};
use crate::pick::{self, Capabilities, PickOutcome};

pub use gtk::glib::ExitCode;

const APP_ID: &str = "dev.pickolor.Pickolor";

const CSS: &str = r#"
.pick-button {
    padding: 5px 14px;
    font-weight: 600;
}
.format-chip {
    padding: 5px 10px;
    min-height: 0;
    font-weight: 600;
}
.value-entry {
    font-family: "JetBrains Mono", "Noto Sans Mono", monospace;
    font-size: 14px;
    font-weight: 500;
    min-height: 38px;
    border-radius: 12px;
}
.section-label {
    font-weight: 600;
}
.percent-label {
    font-weight: 600;
    font-feature-settings: "tnum";
}
"#;

thread_local! {
    static ACTIVE_UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

/// Starts the GTK application on the current thread.
pub fn run() -> ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| install_css());
    app.connect_activate(|app| {
        let ui = build_ui(app);
        ui.wire();
        ui.refresh(true);
        ui.window.present();
        ACTIVE_UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
        ui.window.connect_close_request(|_| {
            ACTIVE_UI.with(|slot| {
                slot.borrow_mut().take();
            });
            glib::Propagation::Proceed
        });
        ui.probe_async();
    });
    app.run()
}

fn install_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn run_task<T, F, G>(task: F, on_done: G)
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    G: FnOnce(T) + 'static,
{
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(task());
    });
    glib::MainContext::default().spawn_local(async move {
        if let Ok(value) = receiver.recv().await {
            on_done(value);
        }
    });
}

struct Ui {
    state: RefCell<PickerState>,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    preview: gtk::DrawingArea,
    recents: gtk::DrawingArea,
    recent_colors: RefCell<Vec<Color>>,
    field: gtk::DrawingArea,
    hue: gtk::DrawingArea,
    alpha: gtk::DrawingArea,
    entry: gtk::Entry,
    copy_button: gtk::Button,
    error_label: gtk::Label,
    format_buttons: [gtk::ToggleButton; 3],
    alpha_label: gtk::Label,
    pick_button: gtk::Button,
    capabilities: Cell<Capabilities>,
    picking: Cell<bool>,
    syncing: Cell<bool>,
}

fn build_ui(app: &adw::Application) -> Rc<Ui> {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Pickolor")
        .default_width(396)
        .default_height(720)
        .build();
    // A fixed-size window opens floating on tiling Wayland compositors such
    // as niri, which is the right default for a compact picker utility.
    window.set_size_request(396, 720);
    window.set_resizable(false);

    let pick_button = gtk::Button::builder()
        .label("Pick")
        .icon_name("color-select-symbolic")
        .tooltip_text("Checking for a screen picker…")
        .sensitive(false)
        .build();
    pick_button.add_css_class("pick-button");
    pick_button.add_css_class("suggested-action");

    let menu = gio::Menu::new();
    menu.append(Some("About Pickolor"), Some("win.about"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .tooltip_text("Main menu")
        .build();

    let header = adw::HeaderBar::new();
    header.pack_start(&pick_button);
    header.pack_end(&menu_button);

    let preview = gtk::DrawingArea::builder()
        .content_height(132)
        .hexpand(true)
        .build();

    let mut recent_colors = load_recents();
    let initial_state = PickerState::default();
    if recent_colors.is_empty() {
        recent_colors.push(initial_state.color);
    }
    let recents = gtk::DrawingArea::builder()
        .content_height(26)
        .hexpand(true)
        .tooltip_text("Recent colors")
        .build();

    let hex_button = gtk::ToggleButton::with_label("HEX");
    let rgb_button = gtk::ToggleButton::with_label("RGB");
    let oklch_button = gtk::ToggleButton::with_label("OKLCH");
    hex_button.set_active(true);
    rgb_button.set_group(Some(&hex_button));
    oklch_button.set_group(Some(&hex_button));
    let format_buttons = [hex_button, rgb_button, oklch_button];
    let format_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    format_box.add_css_class("linked");
    for button in &format_buttons {
        button.set_hexpand(true);
        button.add_css_class("format-chip");
        format_box.append(button);
    }

    let entry = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text("#4672F9")
        .tooltip_text("Edit the value and press Enter to apply")
        .build();
    entry.add_css_class("value-entry");
    let copy_button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy value")
        .build();
    copy_button.add_css_class("flat");
    copy_button.add_css_class("circular");
    let value_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    value_row.append(&entry);
    value_row.append(&copy_button);

    let error_label = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    error_label.add_css_class("error");
    error_label.add_css_class("caption");

    let field = gtk::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .content_height(240)
        .width_request(160)
        .build();
    let hue = gtk::DrawingArea::builder()
        .vexpand(true)
        .content_height(240)
        .width_request(28)
        .build();
    let field_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    field_row.set_vexpand(true);
    field_row.append(&field);
    field_row.append(&hue);

    let section_label = gtk::Label::builder()
        .label("Opacity")
        .xalign(0.0)
        .hexpand(true)
        .build();
    section_label.add_css_class("section-label");
    let alpha_label = gtk::Label::builder()
        .label("100%")
        .xalign(1.0)
        .width_chars(4)
        .build();
    alpha_label.add_css_class("percent-label");
    let alpha_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    alpha_header.append(&section_label);
    alpha_header.append(&alpha_label);
    let alpha = gtk::DrawingArea::builder()
        .content_height(30)
        .hexpand(true)
        .build();
    let alpha_section = gtk::Box::new(gtk::Orientation::Vertical, 4);
    alpha_section.append(&alpha_header);
    alpha_section.append(&alpha);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    content.append(&preview);
    content.append(&recents);
    content.append(&format_box);
    content.append(&value_row);
    content.append(&error_label);
    content.append(&field_row);
    content.append(&alpha_section);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
    toolbar.set_content(Some(&content));

    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&toolbar));
    window.set_content(Some(&toast_overlay));

    Rc::new(Ui {
        state: RefCell::new(initial_state),
        window,
        toast_overlay,
        preview,
        recents,
        recent_colors: RefCell::new(recent_colors),
        field,
        hue,
        alpha,
        entry,
        copy_button,
        error_label,
        format_buttons,
        alpha_label,
        pick_button,
        capabilities: Cell::new(Capabilities::default()),
        picking: Cell::new(false),
        syncing: Cell::new(false),
    })
}

impl Ui {
    fn push_recent(&self, color: Color) {
        let key = color.to_rgba8();
        let mut colors = self.recent_colors.borrow_mut();
        if colors.first().is_some_and(|first| first.to_rgba8() == key) {
            return;
        }
        colors.retain(|existing| existing.to_rgba8() != key);
        colors.insert(0, color);
        colors.truncate(RECENT_SLOTS);
        self.recents.queue_draw();
        save_recents(&colors);
    }

    fn click_recent(&self, x: f64) {
        let width = f64::from(self.recents.width().max(1));
        let Some(index) = draw::recent_slot_at(x, width) else {
            return;
        };
        let Some(color) = self.recent_colors.borrow().get(index).copied() else {
            return;
        };
        self.state.borrow_mut().apply_color(color);
        self.refresh(true);
        self.push_recent(color);
    }

    fn toast(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_timeout(2);
        self.toast_overlay.add_toast(toast);
    }

    fn clear_error(&self) {
        self.entry.remove_css_class("error");
        self.error_label.set_visible(false);
    }

    fn refresh(&self, sync_entry: bool) {
        self.preview.queue_draw();
        self.field.queue_draw();
        self.hue.queue_draw();
        self.alpha.queue_draw();

        let (format, percent) = {
            let state = self.state.borrow();
            (state.format, state.alpha_percent())
        };
        self.alpha_label.set_text(&format!("{percent:.0}%"));

        self.syncing.set(true);
        for (button, candidate) in self.format_buttons.iter().zip(Format::ALL) {
            button.set_active(candidate == format);
        }
        self.syncing.set(false);

        if sync_entry || !self.entry.has_focus() {
            let text = self.state.borrow().color.format(format);
            if self.entry.text() != text {
                self.entry.set_text(&text);
            }
            self.clear_error();
        }
    }

    fn apply_entry(self: &Rc<Self>, revert_on_error: bool) {
        let format = self.state.borrow().format;
        let current = self.state.borrow().color.format(format);
        let text = self.entry.text().trim().to_owned();
        if text == current {
            self.clear_error();
            return;
        }
        if text.is_empty() {
            if revert_on_error {
                self.entry.set_text(&current);
            }
            self.clear_error();
            return;
        }

        match Color::parse(format, &text) {
            Ok(parsed) => {
                self.state.borrow_mut().apply_color(parsed.color);
                self.refresh(true);
                self.push_recent(self.state.borrow().color);
                if parsed.gamut_mapped {
                    self.toast("Outside sRGB: chroma was reduced");
                }
            }
            Err(error) => {
                if revert_on_error {
                    self.entry.set_text(&current);
                    self.clear_error();
                } else {
                    self.entry.add_css_class("error");
                    self.error_label.set_text(&error.to_string());
                    self.error_label.set_visible(true);
                }
            }
        }
    }

    fn set_field_position(&self, x: f64, y: f64) {
        let w = f64::from(self.field.width().max(1));
        let h = f64::from(self.field.height().max(1));
        let s = (x / w).clamp(0.0, 1.0) as f32;
        let v = (1.0 - (y / h).clamp(0.0, 1.0)) as f32;
        let mut state = self.state.borrow_mut();
        let hue = state.hsv.h;
        state.set_hsv(Hsv { h: hue, s, v });
        drop(state);
        self.refresh(true);
    }

    fn set_hue_position(&self, y: f64) {
        let h = f64::from(self.hue.height().max(1));
        let hue = (y / h).clamp(0.0, 1.0) as f32 * 360.0;
        let mut state = self.state.borrow_mut();
        let hsv = state.hsv;
        state.set_hsv(Hsv {
            h: hue,
            s: hsv.s,
            v: hsv.v,
        });
        drop(state);
        self.refresh(true);
    }

    fn set_alpha_position(&self, x: f64) {
        let w = f64::from(self.alpha.width().max(1));
        let usable = (w - ALPHA_PAD * 2.0).max(1.0);
        let alpha = ((x - ALPHA_PAD) / usable).clamp(0.0, 1.0);
        self.state
            .borrow_mut()
            .set_alpha_percent(alpha as f32 * 100.0);
        self.refresh(true);
    }

    fn copy_value(&self) {
        let text = {
            let state = self.state.borrow();
            state.color.format(state.format)
        };
        self.window.clipboard().set_text(&text);
        self.toast(&format!("Copied {text}"));
    }

    fn probe_async(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        run_task(pick::probe, move |capabilities| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            ui.capabilities.set(capabilities);
            let available = capabilities.any();
            ui.pick_button.set_sensitive(available);
            ui.pick_button.set_tooltip_text(Some(if available {
                "Pick a color from the screen"
            } else {
                "No screen picker is available on this desktop"
            }));
        });
    }

    fn start_pick(self: &Rc<Self>) {
        if self.picking.get() || !self.capabilities.get().any() {
            return;
        }
        self.picking.set(true);
        self.pick_button.set_sensitive(false);
        self.window.set_visible(false);

        let capabilities = self.capabilities.get();
        let weak = Rc::downgrade(self);
        run_task(
            move || {
                // Give the compositor a moment to present the desktop without
                // our window before the frozen screen is captured.
                std::thread::sleep(Duration::from_millis(110));
                pick::pick(capabilities)
            },
            move |outcome| {
                if let Some(ui) = weak.upgrade() {
                    ui.finish_pick(outcome);
                }
            },
        );
    }

    fn finish_pick(self: &Rc<Self>, outcome: PickOutcome) {
        self.picking.set(false);
        self.pick_button
            .set_sensitive(self.capabilities.get().any());
        self.window.present();
        match outcome {
            PickOutcome::Picked(color) => {
                let color = color.with_alpha(1.0);
                self.state.borrow_mut().apply_color(color);
                self.refresh(true);
                self.push_recent(color);
                self.toast(&format!("Picked {}", color.format(Format::Hex)));
            }
            PickOutcome::Cancelled => {}
            PickOutcome::Failed(reason) => {
                eprintln!("pickolor: screen pick failed: {reason}");
                self.toast(&format!("Screen pick failed: {}", summarize(&reason)));
            }
        }
    }

    fn show_about(&self) {
        let about = adw::AboutDialog::builder()
            .application_name("Pickolor")
            .application_icon("color-select-symbolic")
            .developer_name("Pickolor contributors")
            .version(env!("CARGO_PKG_VERSION"))
            .comments("A fast Wayland color picker built with Rust, GTK4 and libadwaita.")
            .build();
        about.present(Some(&self.window));
    }

    fn wire(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.preview.set_draw_func(move |_, cr, w, h| {
            if let Some(ui) = weak.upgrade() {
                let state = ui.state.borrow();
                draw::preview(cr, w, h, &state);
            }
        });
        let weak = Rc::downgrade(self);
        self.field.set_draw_func(move |_, cr, w, h| {
            if let Some(ui) = weak.upgrade() {
                let state = ui.state.borrow();
                draw::color_field(cr, w, h, &state);
            }
        });
        let weak = Rc::downgrade(self);
        self.hue.set_draw_func(move |_, cr, w, h| {
            if let Some(ui) = weak.upgrade() {
                let state = ui.state.borrow();
                draw::hue_strip(cr, w, h, &state);
            }
        });
        let weak = Rc::downgrade(self);
        self.alpha.set_draw_func(move |_, cr, w, h| {
            if let Some(ui) = weak.upgrade() {
                let state = ui.state.borrow();
                draw::alpha_strip(cr, w, h, &state);
            }
        });
        let weak = Rc::downgrade(self);
        self.recents.set_draw_func(move |_, cr, w, h| {
            if let Some(ui) = weak.upgrade() {
                let colors = ui.recent_colors.borrow();
                draw::recents(cr, w, h, &colors);
            }
        });
        {
            let weak = Rc::downgrade(self);
            let click = gtk::GestureClick::new();
            click.set_button(gtk::gdk::BUTTON_PRIMARY);
            click.connect_released(move |_, _, x, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.click_recent(x);
                }
            });
            self.recents.add_controller(click);
        }

        self.wire_field_drag();
        self.wire_hue_drag();
        self.wire_alpha_drag();

        for (index, button) in self.format_buttons.iter().enumerate() {
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                if !button.is_active() {
                    return;
                }
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if ui.syncing.get() {
                    return;
                }
                let format = Format::ALL[index];
                let changed = ui.state.borrow().format != format;
                if changed {
                    ui.apply_entry(true);
                    ui.state.borrow_mut().format = format;
                    ui.refresh(true);
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.entry.connect_activate(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.apply_entry(false);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.entry.connect_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.clear_error();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let focus = gtk::EventControllerFocus::new();
            focus.connect_leave(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.apply_entry(true);
                }
            });
            self.entry.add_controller(focus);
        }

        {
            let weak = Rc::downgrade(self);
            self.copy_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.copy_value();
                }
            });
        }

        {
            let weak = Rc::downgrade(self);
            self.pick_button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.start_pick();
                }
            });
        }

        let about_action = gio::SimpleAction::new("about", None);
        let weak = Rc::downgrade(self);
        about_action.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.show_about();
            }
        });
        self.window.add_action(&about_action);
    }

    fn wire_field_drag(self: &Rc<Self>) {
        let origin = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        let drag = gtk::GestureDrag::new();
        {
            let weak = Rc::downgrade(self);
            let origin = origin.clone();
            drag.connect_drag_begin(move |_, x, y| {
                origin.set((x, y));
                if let Some(ui) = weak.upgrade() {
                    ui.set_field_position(x, y);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_update(move |_, dx, dy| {
                if let Some(ui) = weak.upgrade() {
                    let (sx, sy) = origin.get();
                    ui.set_field_position(sx + dx, sy + dy);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_end(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.field.add_controller(drag);
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        {
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, x, y| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_field_position(x, y);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.field.add_controller(click);
    }

    fn wire_hue_drag(self: &Rc<Self>) {
        let start_y = Rc::new(Cell::new(0.0_f64));
        let drag = gtk::GestureDrag::new();
        {
            let weak = Rc::downgrade(self);
            let start_y = start_y.clone();
            drag.connect_drag_begin(move |_, _, y| {
                start_y.set(y);
                if let Some(ui) = weak.upgrade() {
                    ui.set_hue_position(y);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_update(move |_, _, dy| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_hue_position(start_y.get() + dy);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_end(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.hue.add_controller(drag);
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        {
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, _, y| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_hue_position(y);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.hue.add_controller(click);
    }

    fn wire_alpha_drag(self: &Rc<Self>) {
        let start_x = Rc::new(Cell::new(0.0_f64));
        let drag = gtk::GestureDrag::new();
        {
            let weak = Rc::downgrade(self);
            let start_x = start_x.clone();
            drag.connect_drag_begin(move |_, x, _| {
                start_x.set(x);
                if let Some(ui) = weak.upgrade() {
                    ui.set_alpha_position(x);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_update(move |_, dx, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_alpha_position(start_x.get() + dx);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            drag.connect_drag_end(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.alpha.add_controller(drag);
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        {
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, x, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.set_alpha_position(x);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let color = ui.state.borrow().color;
                    ui.push_recent(color);
                }
            });
        }
        self.alpha.add_controller(click);
    }
}

fn recents_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".local/state"),
    };
    Some(base.join("pickolor").join("recent-colors"))
}

fn load_recents() -> Vec<Color> {
    let Some(path) = recents_path() else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut colors: Vec<Color> = Vec::with_capacity(RECENT_SLOTS);
    for line in text.lines() {
        let Ok(parsed) = Color::parse(Format::Hex, line.trim()) else {
            continue;
        };
        let key = parsed.color.to_rgba8();
        if colors.iter().any(|existing| existing.to_rgba8() == key) {
            continue;
        }
        colors.push(parsed.color);
        if colors.len() == RECENT_SLOTS {
            break;
        }
    }
    colors
}

fn save_recents(colors: &[Color]) {
    let Some(path) = recents_path() else {
        return;
    };
    let Some(parent) = Path::new(&path).parent() else {
        return;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        eprintln!("pickolor: could not create recent-colors directory: {error}");
        return;
    }
    let mut text = String::with_capacity(colors.len() * 10);
    for color in colors {
        text.push_str(&color.format(Format::Hex));
        text.push('\n');
    }
    let temporary = path.with_extension("tmp");
    if let Err(error) = fs::write(&temporary, text).and_then(|()| fs::rename(&temporary, &path)) {
        eprintln!("pickolor: could not save recent colors: {error}");
    }
}

fn summarize(message: &str) -> String {
    const LIMIT: usize = 140;
    let first_line = message.lines().next().unwrap_or(message).trim();
    if first_line.chars().count() <= LIMIT {
        first_line.to_owned()
    } else {
        let mut short = first_line.chars().take(LIMIT).collect::<String>();
        short.push('…');
        short
    }
}
