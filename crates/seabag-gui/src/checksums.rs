//! Checksums of files, and whether they are the expected ones.

use std::{path::PathBuf, rc::Rc};

use adw::prelude::*;
use gtk::glib;
use seabag_engine::{
    hash::Algorithm,
    proto::{Event, Job},
};

use crate::{
    job::{Task, spawn},
    text::{failure, file_name, tr, trf},
    widgets::{group, icon_button, set_class},
};

/// The one everybody publishes comes first.
const ORDER: [Algorithm; 6] = [
    Algorithm::Sha256,
    Algorithm::Sha512,
    Algorithm::Blake3,
    Algorithm::Sha1,
    Algorithm::Md5,
    Algorithm::Crc32,
];

/// Resolves when the dialog is closed.
pub async fn show(parent: Option<&gtk::Widget>, files: Vec<PathBuf>) {
    let files: Vec<PathBuf> = files.into_iter().filter(|file| file.is_file()).collect();
    let Some(first) = files.first() else { return };
    // One file with every algorithm, or many files with the usual one.
    let single = files.len() == 1;
    let subjects: Vec<(PathBuf, Algorithm)> = if single {
        ORDER.iter().map(|algorithm| (first.clone(), *algorithm)).collect()
    } else {
        files.iter().map(|file| (file.clone(), Algorithm::Sha256)).collect()
    };
    let rows: Vec<adw::ActionRow> = subjects
        .iter()
        .map(|(file, algorithm)| {
            let title = if single { algorithm.name().to_owned() } else { file_name(file) };
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(title)
                .subtitle(tr("Calculating…"))
                .subtitle_selectable(true)
                .css_classes(["property", "monospace"])
                .build();
            let copy = icon_button("edit-copy-symbolic", &tr("Copy"));
            copy.set_sensitive(false);
            copy.connect_clicked(glib::clone!(
                #[weak]
                row,
                move |button| button.clipboard().set_text(&row.subtitle().unwrap_or_default())
            ));
            row.add_suffix(&copy);
            // Enabled together with the value.
            row.connect_subtitle_notify(glib::clone!(
                #[weak]
                copy,
                move |_| copy.set_sensitive(true)
            ));
            row
        })
        .collect();

    let expected = adw::EntryRow::builder().title(tr("Compare with a Known Checksum")).build();
    let verdict = gtk::Image::builder().visible(false).build();
    expected.add_suffix(&verdict);
    let compare = glib::clone!(
        #[strong]
        rows,
        #[weak]
        verdict,
        #[weak]
        expected,
        move || {
            // Pasted from a file of sha256sum there is a file name behind it.
            let text = expected.text().to_lowercase();
            let wanted = text.split_whitespace().next().unwrap_or_default();
            let known = !wanted.is_empty()
                && rows.iter().any(|row| row.subtitle().is_some_and(|value| value == wanted));
            verdict.set_visible(!wanted.is_empty());
            let (icon, tip) = if known {
                ("emblem-ok-symbolic", tr("They match"))
            } else {
                ("dialog-warning-symbolic", tr("No match"))
            };
            verdict.set_icon_name(Some(icon));
            verdict.set_tooltip_text(Some(&tip));
            set_class(&expected, "success", known);
            set_class(&expected, "error", !known && !wanted.is_empty());
        }
    );
    expected.connect_changed(glib::clone!(
        #[strong]
        compare,
        move |_| compare()
    ));

    let page = adw::PreferencesPage::new();
    page.add(&group(None, &[expected.upcast_ref()]));
    let widgets: Vec<&gtk::Widget> = rows.iter().map(|row| row.upcast_ref()).collect();
    page.add(&group(None, &widgets));
    let subtitle = if single { file_name(first) } else { Algorithm::Sha256.name().to_owned() };
    let title = adw::WindowTitle::new(&tr("Checksums"), &subtitle);
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&header);
    let dialog = adw::Dialog::builder()
        .title(tr("Checksums"))
        .content_width(620)
        .content_height(if single { 560 } else { 480 })
        .child(&view)
        .build();

    let algorithms = if single { ORDER.to_vec() } else { vec![Algorithm::Sha256] };
    match Task::start(&Job::Hash { files, algorithms }) {
        Ok(task) => {
            let task = Rc::new(task);
            // Closing the dialog ends the work.
            let running = std::cell::RefCell::new(Some(task.clone()));
            dialog.connect_closed(move |_| {
                if let Some(task) = running.take() {
                    task.cancel();
                }
            });
            spawn(async move {
                let result = task
                    .run(
                        || None,
                        "",
                        |event| {
                            if let Event::Checksum { file, algorithm, value } = event {
                                let at = subjects
                                    .iter()
                                    .position(|(path, other)| path == file && other == algorithm);
                                if let Some(row) = at.and_then(|at| rows.get(at)) {
                                    row.set_subtitle(value);
                                    compare();
                                }
                            }
                        },
                    )
                    .await;
                if let Err(problem) = result
                    && !problem.is_cancelled()
                {
                    title.set_subtitle(&trf("Failed: {detail}", &[("detail", &failure(&problem))]));
                }
            });
        }
        Err(problem) => title.set_subtitle(&failure(&problem)),
    }
    let (sender, closed) = async_channel::bounded::<()>(1);
    dialog.connect_closed(move |_| {
        let _ = sender.try_send(());
    });
    dialog.present(parent);
    let _ = closed.recv().await;
}
