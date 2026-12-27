//! Tell about problems: what went wrong, for which file.

use adw::prelude::*;
use seabag_engine::proto::Warning;

use crate::{
    text::{tr, trn, warning},
    widgets::group,
};

/// Files with a problem in the archive or folder `subject`.
pub struct Problems {
    pub subject: String,
    pub lines: Vec<(String, String)>,
}

impl Problems {
    pub fn new(subject: &str, warnings: &[Warning]) -> Problems {
        let lines = warnings.iter().map(|one| (one.path.clone(), warning(one))).collect();
        Problems { subject: subject.to_owned(), lines }
    }
}

/// Resolves when the dialog is closed.
pub async fn show(parent: Option<&gtk::Widget>, heading: &str, problems: &[Problems]) {
    let page = adw::PreferencesPage::new();
    for problem in problems.iter().filter(|problem| !problem.lines.is_empty()) {
        let rows: Vec<adw::ActionRow> = problem
            .lines
            .iter()
            .map(|(name, text)| {
                let row = adw::ActionRow::builder().use_markup(false).title(name).subtitle(text).build();
                row.set_title_lines(2);
                row.set_subtitle_selectable(true);
                row
            })
            .collect();
        let rows: Vec<&gtk::Widget> = rows.iter().map(|row| row.upcast_ref()).collect();
        let list = group(None, &rows);
        // Preferences groups read their title as markup.
        list.set_title(&gtk::glib::markup_escape_text(&problem.subject));
        page.add(&list);
    }
    let count: usize = problems.iter().map(|problem| problem.lines.len()).sum();
    let title = adw::WindowTitle::new(heading, &trn("{n} problem", "{n} problems", count as u64, &[]));
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::builder().title_widget(&title).build());
    let dialog = adw::Dialog::builder()
        .title(tr("Problems"))
        .content_width(520)
        .content_height(420)
        .child(&view)
        .build();
    let (sender, receiver) = async_channel::bounded::<()>(1);
    dialog.connect_closed(move |_| {
        let _ = sender.try_send(());
    });
    dialog.present(parent);
    let _ = receiver.recv().await;
}
