use adw::subclass::prelude::*;
use core::hint::cold_path;
use core::sync::atomic::{AtomicBool, Ordering};
use glib::Object;
use gtk::{gdk, glib};
use std::sync::Arc;

use crate::library::song::SharedSongExt;
use crate::library::unload_unused::UsedBy;
use crate::library::{Library, library_tx};
use crate::player::QueueItem;
use crate::ui::UpdateUI;
use crate::util::format_duration_ms;

mod imp;

glib::wrapper! {
    /// # Safety invariants
    /// `queue_item` on `imp::QueueItemObject` must be assigned (construct using `QueueItemObject::new()`)
    pub struct QueueItemObject(ObjectSubclass<imp::QueueItemObject>);
}

impl QueueItemObject {
    #[inline]
    #[must_use]
    pub fn new(index: u32, playing: bool, item: QueueItem) -> Self {
        let queue_object: QueueItemObject = Object::builder()
            .property("index", index)
            .property("playing", playing)
            .build();
        queue_object.assign_info(&item);
        let _ = queue_object.imp().queue_item.set(item);
        queue_object
    }

    #[inline]
    pub fn assign_info(&self, item: &QueueItem) {
        match &item {
            QueueItem::Song(song) => {
                if let Ok(Some(song_info)) = song.try_inspect_basic().as_deref() {
                    self.set_title(&*song_info.title);
                    self.set_subtitle(&*song_info.artist);
                    self.set_suffix(format_duration_ms(song_info.duration_ms));
                } else {
                    cold_path(); // Lazy-loading should not happen in most cases
                    let item = item.clone();
                    let song = Arc::clone(song);
                    let index = self.index() as usize;
                    Library::run_task(library_tx(), move || {
                        song.load_basic_and(move |_| {
                            UpdateUI::QueueInfoLoaded { index, item }.send();
                        });
                    });
                }
                if let Ok(thumbnail) = song.try_inspect_thumbnail()
                    && let Some(thumbnail) = thumbnail.as_ref()
                {
                    self.set_artwork(thumbnail);
                }
            }
            QueueItem::Stopper(stopper) => self.set_title(stopper.display_name()),
        }
    }

    /// Loads the artwork thumbnail in a background thread
    pub fn load_artwork(&self) {
        let imp = self.imp();
        let index = self.index() as usize;
        let item = imp.queue_item().clone();
        let is_visible = Arc::clone(&imp.is_visible);
        is_visible.store(true, Ordering::Release);
        Library::run_task(library_tx(), move || {
            if is_visible.load(Ordering::Acquire)
                && let QueueItem::Song(song) = item
            {
                drop(song.load_thumbnail(UsedBy::SongQueue, false));
                UpdateUI::QueueArtworkLoaded { index, song }.send();
            }
        });
    }

    /// Returns a reference to the `QueueItem` associated with this object
    #[must_use]
    pub fn queue_item(&self) -> &QueueItem {
        self.imp().queue_item()
    }

    /// Returns `true` if the item is currently shown in the UI,
    /// otherwise it returns `false`
    #[must_use]
    pub fn is_visible(&self) -> &Arc<AtomicBool> {
        &self.imp().is_visible
    }
}

#[derive(Default)]
pub struct QueueItemData {
    index: u32,
    playing: bool,
    title: String,
    subtitle: String,
    suffix: String,
    artwork: Option<gdk::Texture>,
    selected: bool,
}
