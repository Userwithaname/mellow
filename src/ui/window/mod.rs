use adw::{prelude::*, subclass::prelude::*};
use core::sync::atomic::Ordering;
use gdk::{DragAction, FileList};
use gio::Settings;
use glib::Object;
use gtk::{Orientation, gdk, gio, glib};
use std::time::Instant;

use crate::about;
use crate::excuses::EXP_INIT;
use crate::library::{LibraryRequest, library_tx, song};
use crate::player::PlayerRequest;
use crate::ui::{Application, UpdateUI, actions::WindowActions};
use crate::util::serialize_list;

pub mod imp;

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements
            gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl Window {
    /// Constructs a new `Window` instance
    ///
    /// Call `load_and_init` to complete initialization
    #[inline]
    #[must_use]
    pub fn new(app: &Application, width: i32, height: i32) -> Self {
        let window: Self = Object::builder()
            .property("application", app)
            .property("default-width", width)
            .property("default-height", height)
            .property("icon-name", about::APP_ID)
            .property("title", about::APP_NAME)
            .build();
        window.imp().init_settings_page(app.style_manager());
        window
    }

    /// Sets up functionality to accept external file drops
    ///
    /// # Panics
    /// The function panics if any file path is not valid UTF-8
    #[inline]
    fn setup_drop_files(&self) {
        let drop_target =
            gtk::DropTarget::new(FileList::static_type(), DragAction::COPY | DragAction::MOVE);
        let drop_overlay = self.imp().drop_overlay.get();
        // TODO: Only show overlay for supported files
        drop_target.connect_accept({
            let window = self.to_owned();
            let drop_overlay = drop_overlay.clone();
            move |_, _| {
                let accept = window.dialogs().n_items() == 0 && window.focus_child().is_none();
                drop_overlay.set_visible(accept);
                accept
            }
        });
        drop_target.connect_leave(move |_| drop_overlay.set_visible(false));
        drop_target.connect_drop(|_, value, _, _| {
            let files = (value.get::<FileList>().unwrap().files().iter())
                .map(|file| file.path().unwrap())
                .collect();
            LibraryRequest::QueueFromPaths(files).send();
            true
        });
        self.add_controller(drop_target);
    }

    /// Saves the current window size to the settings
    ///
    /// # Errors
    /// The function errors if `settings` does not include the necessary keys
    #[inline]
    pub fn save_window_size(&self, settings: &Settings) -> Result<(), glib::error::BoolError> {
        settings.set_int("window-width", self.size(Orientation::Horizontal))?;
        settings.set_int("window-height", self.size(Orientation::Vertical))?;
        Ok(())
    }

    /// Saves all settings and the player state and prepares
    /// for shutdown, uninitializing various components
    ///
    /// # Errors
    /// The function errors if `settings` does not include the necessary keys
    ///
    /// # Panics
    /// Panics if the `settings` field has not been initialized
    pub fn save_and_uninit(&self) -> Result<(), glib::error::BoolError> {
        UpdateUI::Uninit.send();

        let imp = self.imp();
        let settings_page = &imp.settings_page;
        let remember_queue = settings_page.remembers_queue();
        let remember_time = settings_page.remembers_time();

        let library_tx = library_tx();
        LibraryRequest::CancelRebuild(Instant::now()).send_with(library_tx);
        LibraryRequest::Uninit.send_with(library_tx);
        PlayerRequest::Uninit(remember_queue, remember_time).send();

        imp.albums_page.uninit();
        imp.songs_page.uninit();
        imp.queue_page.uninit();

        let settings = imp.settings.get().expect(EXP_INIT);
        settings.set_double("volume", settings_page.volume())?;
        settings.set_boolean("gapless", settings_page.gapless())?;
        settings.set_boolean("play-in-background", settings_page.play_in_background())?;
        settings.set_enum("startup-queue", *settings_page.startup_queue() as i32)?;
        settings.set_boolean("remember-time", remember_time)?;
        settings.set_boolean("adaptive-colors", settings_page.adaptive_colors())?;
        settings.set_enum("color-scheme", settings_page.color_scheme().cast_signed())?;

        if let Some(directories) = &*settings_page.directories() {
            settings.set_string("directories", &serialize_list(directories))?;
        }

        settings.set_boolean(
            "thumbnail-caching",
            song::ENABLE_THUMBNAIL_CACHE.load(Ordering::Relaxed),
        )?;

        settings.set_string(
            "songs-sort",
            imp.songs_page.get_sort_config().ordering.to_str(),
        )?;
        settings.set_string(
            "albums-sort",
            imp.albums_page.get_sort_config().ordering.to_str(),
        )?;
        settings.set_string(
            "artists-sort",
            imp.artists_page.get_sort_config().ordering.to_str(),
        )?;

        settings.set_boolean("songs-shuffle", imp.songs_page.get_shuffle())?;
        settings.set_boolean("albums-shuffle", imp.albums_page.get_shuffle())?;
        settings.set_boolean("artists-shuffle", imp.artists_page.get_shuffle())?;

        Ok(())
    }

    /// Loads the settings and initializes the application window
    #[inline]
    pub fn load_and_init(&self, settings: Settings) {
        let imp = self.imp();
        let settings_page = &imp.settings_page;

        // Slider callback `change-value` doesn't work for `set_value()`,
        // so the volume has to be set manually before setting the slider
        let volume = settings.double("volume");
        (settings_page.imp()).handle_set_volume(gtk::ScrollType::Jump, volume);
        settings_page.set_volume(volume);

        settings_page.set_gapless(settings.boolean("gapless"));
        settings_page.set_play_in_background(settings.boolean("play-in-background"));
        settings_page.set_startup_queue(settings.enum_("startup-queue").into());
        settings_page.set_remember_time(settings.boolean("remember-time"));
        settings_page.set_adaptive_colors(settings.boolean("adaptive-colors"));
        settings_page.set_color_scheme(settings.enum_("color-scheme").cast_unsigned());

        song::ENABLE_THUMBNAIL_CACHE
            .store(settings.boolean("thumbnail-caching"), Ordering::Relaxed);

        let songs_sort = settings.string("songs-sort");
        let albums_sort = settings.string("albums-sort");
        let artists_sort = settings.string("artists-sort");
        imp.songs_page.set_sort_mode((&*songs_sort).into());
        imp.albums_page.set_sort_mode((&*albums_sort).into());
        imp.artists_page.set_sort_mode((&*artists_sort).into());

        imp.songs_page
            .set_shuffle(settings.boolean("songs-shuffle"));
        imp.albums_page
            .set_shuffle(settings.boolean("albums-shuffle"));
        imp.artists_page
            .set_shuffle(settings.boolean("artists-shuffle"));

        let _ = imp.settings.set(settings);

        self.setup_actions(&songs_sort, &albums_sort, &artists_sort);
        self.setup_drop_files();
    }
}
