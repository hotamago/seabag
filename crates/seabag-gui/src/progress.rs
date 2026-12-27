//! What a running job looks like: a panel for the main window and a small window for jobs that have none.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::glib;
use seabag_engine::proto::Progress;

use crate::{
    job::Task,
    text::{size, time_left, tr, trf},
};

/// A job that takes less time does not get a window that only flashes up.
const SHOW_AFTER: Duration = Duration::from_millis(600);

pub struct Panel {
    pub root: gtk::Box,
    title: gtk::Label,
    detail: gtk::Label,
    bar: gtk::ProgressBar,
    pause: gtk::Button,
    task: RefCell<Option<Rc<Task>>>,
    speed: Cell<Speed>,
}

/// Bytes for each second, smoothed.
#[derive(Clone, Copy)]
struct Speed {
    at: Instant,
    done: u64,
    value: f64,
}

impl Panel {
    pub fn new() -> Rc<Panel> {
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["heading"])
            .build();
        let detail = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let bar = gtk::ProgressBar::builder().hexpand(true).valign(gtk::Align::Center).build();
        let pause = gtk::Button::builder()
            .icon_name("media-playback-pause-symbolic")
            .tooltip_text(tr("Pause"))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(tr("Cancel"))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let controls = gtk::Box::builder().spacing(6).build();
        controls.append(&bar);
        controls.append(&pause);
        controls.append(&cancel);
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        root.append(&title);
        root.append(&controls);
        root.append(&detail);
        let speed = Cell::new(Speed { at: Instant::now(), done: 0, value: 0.0 });
        let panel = Rc::new(Panel { root, title, detail, bar, pause, task: RefCell::default(), speed });
        panel.pause.connect_clicked(glib::clone!(
            #[weak]
            panel,
            move |button| {
                let Some(task) = panel.task.borrow().clone() else { return };
                let paused = task.toggle_pause();
                let (icon, tooltip) = if paused {
                    ("media-playback-start-symbolic", tr("Continue"))
                } else {
                    ("media-playback-pause-symbolic", tr("Pause"))
                };
                button.set_icon_name(icon);
                button.set_tooltip_text(Some(&tooltip));
                if paused {
                    panel.detail.set_text(&tr("Paused"));
                }
            }
        ));
        cancel.connect_clicked(glib::clone!(
            #[weak]
            panel,
            move |_| panel.cancel()
        ));
        panel
    }

    pub fn cancel(&self) {
        if let Some(task) = &*self.task.borrow() {
            task.cancel();
            self.detail.set_text(&tr("Cancelling…"));
        }
    }

    pub fn start(&self, title: &str, task: Rc<Task>) {
        self.title.set_text(title);
        self.detail.set_text(&tr("Preparing…"));
        self.bar.set_fraction(0.0);
        self.pause.set_icon_name("media-playback-pause-symbolic");
        self.speed.set(Speed { at: Instant::now(), done: 0, value: 0.0 });
        self.task.replace(Some(task));
    }

    pub fn stop(&self) {
        self.task.replace(None);
    }

    pub fn show(&self, progress: &Progress) {
        let mut speed = self.speed.get();
        let elapsed = speed.at.elapsed().as_secs_f64();
        if elapsed > 0.5 {
            let now = progress.done.saturating_sub(speed.done) as f64 / elapsed;
            let value = if speed.value == 0.0 { now } else { speed.value * 0.7 + now * 0.3 };
            speed = Speed { at: Instant::now(), done: progress.done, value };
            self.speed.set(speed);
        }
        let mut parts = Vec::new();
        match progress.total {
            Some(total) if total > 0 => {
                let fraction = (progress.done as f64 / total as f64).min(1.0);
                self.bar.set_fraction(fraction);
                parts.push(format!("{} %", (fraction * 100.0) as u32));
                if speed.value > 0.0 {
                    parts.push(trf("{size}/s", &[("size", &size(speed.value as u64))]));
                    parts.extend(time_left(total.saturating_sub(progress.done) as f64 / speed.value));
                }
            }
            _ => self.bar.pulse(),
        }
        if let Some(name) = progress.current.rsplit('/').next().filter(|name| !name.is_empty()) {
            parts.push(name.to_owned());
        }
        self.detail.set_text(&parts.join("  ·  "));
    }
}

/// A window with a panel that appears when the job takes a while.
pub struct ProgressWindow {
    window: adw::Window,
    pub panel: Rc<Panel>,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
}

impl ProgressWindow {
    pub fn new(app: &impl IsA<gtk::Application>) -> ProgressWindow {
        let panel = Panel::new();
        for margin in ["margin-start", "margin-end", "margin-bottom"] {
            panel.root.set_property(margin, 18);
        }
        panel.root.set_margin_top(6);
        let header = adw::HeaderBar::builder().show_title(false).build();
        let view = adw::ToolbarView::builder().content(&panel.root).build();
        view.add_top_bar(&header);
        let window = adw::Window::builder()
            .application(app)
            .title("Seabag")
            .default_width(440)
            .height_request(120)
            .resizable(false)
            .content(&view)
            .build();
        window.connect_close_request(glib::clone!(
            #[weak]
            panel,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                // The window goes away when the job has cleaned up.
                panel.cancel();
                glib::Propagation::Stop
            }
        ));
        ProgressWindow { window, panel, timer: Rc::default() }
    }

    /// The job is working: show the window when that goes on for a while.
    pub fn show_later(&self) {
        if self.window.is_visible() || self.timer.borrow().is_some() {
            return;
        }
        let (window, timer) = (self.window.clone(), self.timer.clone());
        let source = glib::timeout_add_local_once(SHOW_AFTER, move || {
            timer.take();
            window.present();
        });
        self.timer.replace(Some(source));
    }

    /// The job waits for an answer, and the window would cover the question.
    pub fn do_not_show(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    /// For questions, which belong to the window when it is there.
    pub fn parent(&self) -> Option<gtk::Widget> {
        self.window.is_visible().then(|| self.window.clone().upcast())
    }

    /// Whether the user has seen it, and so may have turned to something else.
    pub fn was_shown(&self) -> bool {
        self.window.is_visible()
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        self.do_not_show();
        self.window.destroy();
    }
}
