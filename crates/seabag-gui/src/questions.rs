//! Dialogs that a job waits for. Without a parent they are windows of their own.

use adw::prelude::*;
use gtk::glib;
use seabag_engine::proto::Conflict;

use crate::text::{size, tr, trf, trn};

pub async fn password(parent: Option<&gtk::Widget>, subject: &str, wrong: bool) -> Option<String> {
    let body = if wrong {
        tr("That was not the right password. Try again.")
    } else {
        trf("“{name}” is encrypted.", &[("name", subject)])
    };
    let dialog = adw::AlertDialog::new(Some(&tr("Password Required")), Some(&body));
    let entry = adw::PasswordEntryRow::builder().title(tr("Password")).activates_default(true).build();
    let list =
        gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    list.append(&entry);
    dialog.set_extra_child(Some(&list));
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("unlock", &tr("Unlock"))]);
    dialog.set_response_appearance("unlock", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("unlock"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("unlock", false);
    entry.connect_changed(glib::clone!(
        #[weak]
        dialog,
        move |entry| dialog.set_response_enabled("unlock", !entry.text().is_empty())
    ));
    dialog.set_focus(Some(&entry));
    let answer = dialog.choose_future(parent).await;
    (answer == "unlock").then(|| entry.text().into())
}

pub async fn conflict(parent: Option<&gtk::Widget>, count: u64, sample: &[String]) -> Option<Conflict> {
    let heading = trn("{n} File Exists Already", "{n} Files Exist Already", count, &[]);
    let mut names = sample.iter().take(3).map(|name| format!("“{name}”")).collect::<Vec<_>>().join("\n");
    if count > 3 {
        names.push_str("\n…");
    }
    let dialog = adw::AlertDialog::new(Some(&heading), Some(&names));
    dialog.add_responses(&[
        ("cancel", &tr("Cancel")),
        ("skip", &tr("Keep the Old Ones")),
        ("both", &tr("Keep Both")),
        ("replace", &tr("Replace")),
    ]);
    dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("both"));
    dialog.set_close_response("cancel");
    dialog.set_prefer_wide_layout(true);
    match dialog.choose_future(parent).await.as_str() {
        "skip" => Some(Conflict::Skip),
        "both" => Some(Conflict::KeepBoth),
        "replace" => Some(Conflict::Replace),
        _ => None,
    }
}

pub async fn suspicious(parent: Option<&gtk::Widget>, subject: &str, packed: u64, unpacked: u64) -> bool {
    let body = trf(
        "“{name}” has {packed} and grows to at least {unpacked}. Archives like this are sometimes made to fill up the disk. Only extract it if you trust where it comes from.",
        &[("name", subject), ("packed", &size(packed)), ("unpacked", &size(unpacked))],
    );
    let dialog = adw::AlertDialog::new(Some(&tr("Extract a Suspicious Archive?")), Some(&body));
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("extract", &tr("Extract Anyway"))]);
    dialog.set_response_appearance("extract", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(parent).await == "extract"
}

/// `action` in the affirmative button, for something that cannot be undone.
pub async fn confirm(parent: Option<&gtk::Widget>, heading: &str, body: &str, action: &str) -> bool {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("yes", action)]);
    dialog.set_response_appearance("yes", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(parent).await == "yes"
}

/// Ask for a name. `taken` says what is wrong with it.
pub async fn name(
    parent: Option<&gtk::Widget>,
    heading: &str,
    action: &str,
    current: &str,
    taken: impl Fn(&str) -> Option<String> + 'static,
) -> Option<String> {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    let entry = adw::EntryRow::builder().title(tr("Name")).text(current).activates_default(true).build();
    let list =
        gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    list.append(&entry);
    dialog.set_extra_child(Some(&list));
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("apply", action)]);
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("apply"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("apply", false);
    let unchanged = current.to_owned();
    entry.connect_changed(glib::clone!(
        #[weak]
        dialog,
        move |entry| {
            let name = entry.text();
            let name = name.trim();
            let problem = match name {
                "" | "." | ".." => Some(String::new()),
                name if name == unchanged => Some(String::new()),
                name if name.contains('/') => Some(tr("A name cannot contain “/”.")),
                name => taken(name),
            };
            dialog.set_response_enabled("apply", problem.is_none());
            dialog.set_body(problem.as_deref().unwrap_or_default());
        }
    ));
    dialog.set_focus(Some(&entry));
    // Like in Files: the part in front of the extension is what usually changes.
    let stem = current.rfind('.').filter(|dot| *dot > 0).unwrap_or(current.len());
    glib::idle_add_local_once(glib::clone!(
        #[weak]
        entry,
        move || entry.select_region(0, entry.text()[..stem].chars().count() as i32)
    ));
    let answer = dialog.choose_future(parent).await;
    (answer == "apply").then(|| entry.text().trim().to_owned())
}
