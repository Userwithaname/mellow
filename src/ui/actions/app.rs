use adw::prelude::*;
use gio::Cancellable;
use gtk::{gio, glib};

use crate::library::LibraryRequest;
use crate::ui::{Application, Window};
use crate::util::fs::music_dir;

#[inline]
pub fn queue_from_disk(window: Window) -> gio::ActionEntry<Application> {
    gio::ActionEntry::builder("queue_from_disk")
        .activate(move |_, _, _| {
            let filter = gtk::FileFilter::new();
            filter.add_mime_type("audio/*");
            filter.add_mime_type("inode/directory");
            // FIX: Read-only should be selected by default
            let file_picker = gtk::FileDialog::builder()
                .modal(true)
                .default_filter(&filter)
                .accept_label("Play Now")
                .initial_folder(&gio::File::for_path(music_dir()))
                .build();

            file_picker.open_multiple(Some(&window), Cancellable::NONE, |dirs| {
                if let Ok(dirs) = dirs {
                    let mut paths = vec![];
                    let mut index = 0;
                    while let Some(path) = dirs.item(index) {
                        paths.push(path.downcast::<gio::File>().unwrap().path().unwrap());
                        index += 1;
                    }
                    LibraryRequest::QueueFromPaths(paths).send();
                }
            });
        })
        .build()
}

#[inline]
pub fn show_window(app: &Application) -> gio::ActionEntry<Application> {
    gio::ActionEntry::builder("show_window")
        .activate(glib::clone!(
            #[weak]
            app,
            move |_, _, _| app.show_window()
        ))
        .build()
}

#[inline]
pub fn quit(app: &Application, window: &Window) -> gio::ActionEntry<Application> {
    gio::ActionEntry::builder("quit")
        .activate(glib::clone!(
            #[weak]
            window,
            #[weak]
            app,
            move |_, _, _| {
                window.close();
                app.quit();
            }
        ))
        .build()
}
