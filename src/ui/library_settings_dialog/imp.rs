use core::cell::RefCell;
use core::sync::atomic::Ordering;
use std::fs;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::time::Instant;

use adw::{prelude::*, subclass::prelude::*};
use gio::Cancellable;
use gtk::CompositeTemplate;
use gtk::{gio, glib};

use crate::library::{Library, LibraryRequest, Songs, library_tx, song};
use crate::ui::{UpdateUI, Window};
use crate::util::fs::{music_dir, songs_file, thumbnails_dir, visit_dirs};

#[derive(Default, CompositeTemplate)]
#[template(file = "library_settings_dialog.ui")]
pub struct LibrarySettingsDialog {
    #[template_child]
    directory_list: TemplateChild<gtk::ListBox>,
    #[template_child]
    enable_backups: TemplateChild<adw::SwitchRow>,
    #[template_child]
    enable_thumbnail_caching: TemplateChild<adw::SwitchRow>,

    directories: RefCell<Vec<String>>,
}

#[gtk::template_callbacks]
impl LibrarySettingsDialog {
    #[template_callback]
    pub fn handle_recover_backup(&self) {
        Self::merge_library_data(|| {
            let songs_file = songs_file();
            [
                Library::deserialize_songs(&songs_file),
                Library::deserialize_songs(&[&songs_file, "~"].concat()),
            ]
            .concat()
        });
    }
    #[template_callback]
    pub fn handle_import_songs(&self) {
        let file_picker = gtk::FileDialog::builder().modal(true).build();
        let window = self.obj().root().and_downcast::<Window>().unwrap();
        file_picker.open(Some(&window), gio::Cancellable::NONE, move |file| {
            if let Ok(file) = file {
                Self::merge_library_data(move || {
                    Library::deserialize_songs(&file.path().unwrap().into_string().unwrap())
                });
            }
        });
    }
    #[template_callback]
    pub fn handle_export_songs(&self) {
        let file_picker = gtk::FileDialog::builder()
            .initial_name("songs")
            .modal(true)
            .build();
        let window = self.obj().root().and_downcast::<Window>().unwrap();
        file_picker.save(Some(&window), gio::Cancellable::NONE, move |file| {
            if let Ok(file) = file {
                Library::run_library_task(library_tx(), move |library| {
                    library.serialize_to_file(&file.path().unwrap().into_string().unwrap());
                });
            }
        });
    }
    fn merge_library_data<S: FnOnce() -> Songs + Send + 'static>(songs: S) {
        Library::run_library_task(library_tx(), |library| {
            library.cancel_library_build(Instant::now());
            let songs = songs();
            library.run_on_build_stopped(Box::new(|library| {
                let songs_len = songs.len();
                library.missing_songs.extend(songs);
                library.start_library_build(Instant::now());
                UpdateUI::Notification(
                    format!("Updated library data ({songs_len} candidates to resolve)"),
                    None,
                )
                .send();
            }));
        });
    }
    #[template_callback]
    pub fn handle_set_thumbnail_caching(&self) {
        song::ENABLE_THUMBNAIL_CACHE
            .store(self.enable_thumbnail_caching.is_active(), Ordering::Relaxed);
    }
    #[template_callback]
    pub fn handle_reset_failed_thumbnails(&self) {
        let mut removed_count = 0;
        let _ = visit_dirs(PathBuf::from(thumbnails_dir()), &mut |path| {
            if !fs::File::open(&path).is_ok_and(|f| BufReader::new(f).read_exact(&mut [0]).is_ok())
                && fs::remove_file(path).is_ok()
            {
                removed_count += 1;
            }
        });
        UpdateUI::Notification(format!("Removed {removed_count} failed thumbnails"), None).send();
    }
    #[template_callback]
    pub fn handle_reset_all_thumbnails(&self) {
        let _ = fs::remove_dir_all(thumbnails_dir());
        Library::run_library_task(library_tx(), |library| {
            for song in library.songs() {
                song.unload_thumbnail();
            }
        });
        UpdateUI::Notification("Cleared all thumbnail cache".to_owned(), None).send();
    }
    #[template_callback]
    pub fn handle_reload_all_tags(&self) {
        // TODO: Ask the user for confirmation, as this may take a long time
        Library::run_library_task(library_tx(), |library| {
            for song in library.songs() {
                song.take_basic();
            }
            library.start_library_build(Instant::now());
        });
        UpdateUI::Notification("Reloading all song tags".to_owned(), None).send();
    }

    #[inline]
    pub fn set_directories(&self, directories: &[String]) {
        for (index, directory) in directories.iter().enumerate() {
            self.insert_directory_row(index, directory.to_owned());
        }
        let add_directory_button = adw::ButtonRow::builder()
            .title("Add Directory")
            .start_icon_name("list-add-symbolic")
            .build();
        add_directory_button.connect_activated({
            let library_settings = self.to_owned();
            move |_| library_settings.directory_picker_dialog()
        });
        self.directory_list.append(&add_directory_button);
    }

    fn insert_directory_row(&self, index: usize, directory: String) {
        let prefix_icon = gtk::Image::builder()
            .icon_name("folder-symbolic")
            .margin_top(8)
            .margin_bottom(8)
            .build();
        let directory_row = adw::ActionRow::builder()
            .title(&directory)
            .selectable(true)
            .build();
        directory_row.add_prefix(&prefix_icon);
        let remove_button = gtk::Button::builder()
            .icon_name("edit-delete-symbolic")
            .margin_top(8)
            .margin_bottom(8)
            .has_tooltip(true)
            .tooltip_text("Remove") // TODO: Support translations
            .css_classes(["flat", "circular"])
            .build();
        remove_button.connect_clicked({
            let directory_row = directory_row.clone();
            let library_settings = self.to_owned();
            move |_| {
                let directory = directory_row.title().to_string();
                library_settings.directory_list.remove(&directory_row);
                let mut directories = library_settings.directories.borrow_mut();
                if let Ok(index) = directories.binary_search(&directory) {
                    directories.remove(index);
                }
            }
        });
        directory_row.add_suffix(&remove_button);
        // IDEA: Track changes, not directories
        self.directories.borrow_mut().insert(index, directory);
        self.directory_list.insert(&directory_row, index as i32);
    }

    pub fn directory_picker_dialog(&self) {
        let filter = gtk::FileFilter::new();
        filter.add_mime_type("inode/directory");
        // FIX: Read-only should be selected by default
        let library_picker = gtk::FileDialog::builder()
            .modal(true)
            .default_filter(&filter)
            .accept_label("Add Library")
            .initial_folder(&gio::File::for_path(music_dir()))
            .build();

        let window = self.obj().root().and_downcast::<Window>().unwrap();
        let library_settings = self.to_owned();
        library_picker.select_multiple_folders(Some(&window), Cancellable::NONE, move |dirs| {
            let Ok(dirs) = dirs else { return };
            let dirs_len = dirs.n_items();
            for i in 0..dirs_len {
                let dir = dirs.item(i).and_downcast::<gio::File>().unwrap();
                let dir = dir.path().unwrap().into_string().unwrap();
                let Err(index) = library_settings.directories.borrow().binary_search(&dir) else {
                    return;
                };
                library_settings.insert_directory_row(index, dir);
            }
        });
    }
}

#[glib::object_subclass]
impl ObjectSubclass for LibrarySettingsDialog {
    const NAME: &str = "MellowLibrarySettingsDialog";
    type Type = super::LibrarySettingsDialog;
    type ParentType = adw::PreferencesDialog;

    fn class_init(class: &mut Self::Class) {
        class.bind_template();
        class.bind_template_callbacks();
    }

    fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
        obj.init_template();
    }
}
impl ObjectImpl for LibrarySettingsDialog {
    fn constructed(&self) {
        let backup_songs_file = [&songs_file(), "~"].concat();
        self.enable_backups
            .set_active(fs::exists(&backup_songs_file).unwrap_or_default());
        self.enable_thumbnail_caching
            .set_active(song::ENABLE_THUMBNAIL_CACHE.load(Ordering::Relaxed));
    }
}

impl WidgetImpl for LibrarySettingsDialog {}
impl AdwDialogImpl for LibrarySettingsDialog {
    fn closed(&self) {
        let directories = self.directories.take();
        LibraryRequest::SetDirectories(directories.into_iter().map(PathBuf::from).collect()).send();

        let backup_songs_file = [&songs_file(), "~"].concat();
        let _ = match self.enable_backups.is_active() {
            true if fs::exists(&backup_songs_file).unwrap_or_default() => return,
            true => fs::write(&backup_songs_file, ""),
            false => fs::remove_file(&backup_songs_file),
        };
    }
}
impl PreferencesDialogImpl for LibrarySettingsDialog {}
