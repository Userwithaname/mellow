use adw::{prelude::*, subclass::prelude::*};
use core::cell::Ref;
use core::ops::{Add, Sub};
use gtk::{gdk, glib};

use crate::excuses::EXP_INIT;
use crate::player::QueueItem;
use crate::ui::QueueSubpage;

mod imp;

glib::wrapper! {
    pub struct QueuePage(ObjectSubclass<imp::QueuePage>)
        @extends adw::NavigationPage, gtk::Widget,
        @implements
            gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::Orientable, gtk::ConstraintTarget;
}

impl QueuePage {
    /// Initializes the `subpage`
    #[inline]
    pub fn init(&self, subpage: QueueSubpage) {
        let _ = self.imp().subpage.set(subpage);
    }

    /// Sets the current playing item index to `index`
    ///
    /// Note: `redraw_queue` should be called afterwards
    #[inline]
    pub fn set_playing_index(&self, index: usize) {
        self.imp().playing_index.set(index);
    }

    /// Returns the current shuffle mode setting (`true`/`false`)
    #[inline]
    #[must_use]
    pub fn get_shuffle(&self) -> bool {
        self.imp().shuffle_toggle.is_active()
    }
    /// Sets the shuffle button state to the value of `shuffle`
    /// (does not change the player shuffle mode)
    pub fn update_shuffle(&self, shuffle: bool) {
        let ui = self.imp();
        #[allow(
            clippy::missing_panics_doc,
            reason = "Initialized in `ObjectImpl::constructed` for `imp::QueuePage`"
        )]
        let shuffle_signal_id = ui.shuffle_signal_handler.get().expect(EXP_INIT);
        ui.shuffle_toggle.block_signal(shuffle_signal_id);
        ui.shuffle_toggle.set_active(shuffle);
        ui.shuffle_toggle.unblock_signal(shuffle_signal_id);
        ui.shuffle_toggle.set_icon_name(match shuffle {
            true => "media-playlist-shuffle-symbolic",
            false => "media-playlist-consecutive-symbolic",
        });
        ui.next_scroll_pos.set(ScrollQueue::ToPlaying);
    }

    /// Returns the current repeat mode setting (`true`/`false`)
    #[inline]
    #[must_use]
    pub fn get_repeat(&self) -> bool {
        self.imp().repeat_toggle.is_active()
    }
    /// Sets the repeat button state to the value of `repeat`
    /// (does not change the player repeat mode)
    pub fn update_repeat(&self, repeat: bool) {
        let ui = self.imp();
        #[allow(
            clippy::missing_panics_doc,
            reason = "Initialized in `ObjectImpl::constructed` for `imp::QueuePage`"
        )]
        let repeat_signal_id = ui.repeat_signal_handler.get().expect(EXP_INIT);
        ui.repeat_toggle.block_signal(repeat_signal_id);
        ui.repeat_toggle.set_active(repeat);
        ui.repeat_toggle.unblock_signal(repeat_signal_id);
    }

    /// Replaces the `queue` and `playing` index, then redraws the UI
    #[inline]
    pub fn update_queue(&self, queue: Box<[QueueItem]>, playing: usize) {
        let queue_page = self.imp();
        queue_page.set_queue_items(queue);
        queue_page.draw_queue(playing);
    }
    /// Redraws the song queue without changing it
    #[inline]
    pub fn redraw_queue(&self) {
        let queue_page = self.imp();
        queue_page.draw_queue(queue_page.playing_index.get());
    }
    /// Recenters the queue UI scroll position using the new playing index
    #[inline]
    pub fn recenter(&self, index: isize) {
        self.imp().recenter_queue(index);
    }

    /// Exits the selection mode if currently active
    #[inline]
    pub fn exit_selection(&self) {
        let queue_page = self.imp();
        if queue_page.selections.borrow().is_empty() {
            queue_page.set_selection_mode(vec![]);
        }
    }

    /// Returns a borrowed reference to the currently assigned song queue
    #[inline]
    #[must_use]
    pub fn borrow_queue(&self) -> Ref<'_, Box<[QueueItem]>> {
        self.imp().song_queue.borrow()
    }

    /// Assigns the info for the queue item at `index`, if the item is visible
    ///
    /// The `index` refers to the entire queue, rather than the subset of visible items
    pub fn assign_info(&self, index: usize, item: &QueueItem) {
        self.imp().assign_info(index, item);
    }

    /// Assigns the `artwork` for the queue item at `index`, if the item is visible
    ///
    /// The `index` refers to the entire queue, rather than the subset of visible items
    #[inline]
    pub fn assign_artwork(&self, index: usize, artwork: Option<&gdk::Texture>) {
        self.imp().assign_artwork(index, artwork);
    }

    /// Empties the list model, cancelling any pending background tasks during drop
    #[inline]
    pub fn uninit(&self) {
        self.imp().uninit();
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ScrollQueue {
    /// Offset the current scroll position by N items (or 0 to retain)
    FromCurrent(i32),
    /// Scroll to the currently playing item
    ToPlaying,
}
impl Default for ScrollQueue {
    #[inline]
    fn default() -> Self {
        ScrollQueue::FromCurrent(0)
    }
}
impl Add<i32> for ScrollQueue {
    type Output = ScrollQueue;
    #[inline]
    fn add(mut self, rhs: i32) -> Self::Output {
        if let ScrollQueue::FromCurrent(ref mut offset) = self {
            *offset += rhs;
        }
        self
    }
}
impl Sub<i32> for ScrollQueue {
    type Output = ScrollQueue;
    #[inline]
    fn sub(mut self, rhs: i32) -> Self::Output {
        if let ScrollQueue::FromCurrent(ref mut offset) = self {
            *offset -= rhs;
        }
        self
    }
}
