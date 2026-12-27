//! Drag entries out of an archive: the files are extracted when the receiver asks for them, not before.

use std::{cell::RefCell, future::Future, path::PathBuf, pin::Pin, rc::Rc};

use gtk::{gdk, gio, glib, prelude::*, subclass::prelude::*};

const URI_LIST: &str = "text/uri-list";

type Files = Pin<Box<dyn Future<Output = Option<Vec<PathBuf>>>>>;
type Extract = Box<dyn FnOnce() -> Files>;

enum State {
    Waiting(Extract),
    Running,
    Ready(Option<Vec<PathBuf>>),
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Provider {
        pub(super) state: Rc<RefCell<Option<State>>>,
        pub(super) finished: RefCell<Vec<async_channel::Sender<()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Provider {
        const NAME: &'static str = "SeabagContentProvider";
        type Type = super::Provider;
        type ParentType = gdk::ContentProvider;
    }

    impl ObjectImpl for Provider {}

    impl ContentProviderImpl for Provider {
        fn formats(&self) -> gdk::ContentFormats {
            gdk::ContentFormats::new(&[URI_LIST])
        }

        fn write_mime_type_future(
            &self,
            _mime_type: &str,
            stream: &gio::OutputStream,
            io_priority: glib::Priority,
        ) -> Pin<Box<dyn Future<Output = Result<(), glib::Error>> + 'static>> {
            let this = self.obj().clone();
            let stream = stream.clone();
            Box::pin(async move {
                let files = this.files().await;
                let files =
                    files.ok_or_else(|| glib::Error::new(gio::IOErrorEnum::Failed, "extraction failed"))?;
                let list: String =
                    files.iter().map(|file| format!("{}\r\n", gio::File::for_path(file).uri())).collect();
                stream.write_all_future(list.into_bytes(), io_priority).await.map_err(|(_, error)| error)?;
                Ok(())
            })
        }
    }
}

glib::wrapper! {
    pub struct Provider(ObjectSubclass<imp::Provider>) @extends gdk::ContentProvider;
}

impl Provider {
    pub fn new(extract: impl FnOnce() -> Files + 'static) -> Provider {
        let provider: Provider = glib::Object::new();
        provider.imp().state.replace(Some(State::Waiting(Box::new(extract))));
        provider
    }

    /// Receivers may ask several times; the work is done once.
    async fn files(&self) -> Option<Vec<PathBuf>> {
        let state = self.imp().state.replace(Some(State::Running));
        match state {
            Some(State::Waiting(extract)) => {
                let files = extract().await;
                self.imp().state.replace(Some(State::Ready(files.clone())));
                self.imp().finished.take();
                files
            }
            Some(State::Ready(files)) => {
                self.imp().state.replace(Some(State::Ready(files.clone())));
                files
            }
            _ => {
                // The sender is dropped when the files are there.
                let (sender, receiver) = async_channel::bounded(1);
                self.imp().finished.borrow_mut().push(sender);
                let _ = receiver.recv().await;
                match &*self.imp().state.borrow() {
                    Some(State::Ready(files)) => files.clone(),
                    _ => None,
                }
            }
        }
    }
}
