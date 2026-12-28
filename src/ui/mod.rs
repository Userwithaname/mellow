use core::time::Duration;
use std::sync::OnceLock;

mod actions;
mod album_object;
mod album_page;
mod albums_page;
mod application;
mod artist_object;
mod artist_page;
mod artists_page;
mod gtk_ext;
mod item_row;
mod item_tile;
mod library_page;
mod library_settings_dialog;
mod list_row;
mod lyric_object;
mod lyrics_page;
mod main_player;
mod queue_item_object;
mod queue_page;
mod queue_subpage;
mod rating;
mod settings_page;
mod song_object;
mod song_page;
mod songs_page;
mod window;

pub use album_object::AlbumObject;
pub use album_page::AlbumPage;
pub use albums_page::AlbumsPage;
pub use application::Application;
pub use artist_object::ArtistObject;
pub use artist_page::ArtistPage;
pub use artists_page::ArtistsPage;
pub use item_row::ItemRow;
pub use item_tile::ItemTile;
pub use library_page::filter::{FilterMode, LibraryFilters};
pub use library_page::sort::{LibrarySort, LibrarySortMode, Sortable};
pub use library_page::{LibraryObject, LibraryPage, SubpageType};
pub use library_settings_dialog::LibrarySettingsDialog;
pub use list_row::ListRow;
pub use lyrics_page::LyricsPage;
pub use main_player::MainPlayer;
pub use queue_item_object::QueueItemObject;
pub use queue_page::QueuePage;
pub use queue_subpage::QueueSubpage;
pub use rating::Rating;
pub use settings_page::{SettingsPage, StartupQueueChoice};
pub use song_object::SongObject;
pub use song_page::SongPage;
pub use songs_page::SongsPage;
pub use window::Window;

use crate::library::{Albums, Artists, Songs, ToQueue};
use crate::library::{SharedAlbum, SharedArtist, SharedSong};
use crate::player::QueueItem;

pub const UI_TIMEOUT: Duration = Duration::from_millis(1000 / 60);

static UI_TX: OnceLock<async_channel::Sender<UpdateUI>> = OnceLock::new();
/// Returns the channel sender for sending requests to the UI using `UpdateUI`
///
/// # Safety
/// Causes undefined behavior if called before `init_channels`
#[inline]
pub fn ui_tx() -> &'static async_channel::Sender<UpdateUI> {
    // SAFETY: `init_channels` runs in `Application::run`, before starting any threads
    unsafe { UI_TX.get().unwrap_unchecked() }
}
/// Initializes the UI channel sender accessed through `ui_tx()`
///
/// # Errors
/// The function returns an error if `UI_TX` has already been initialized
#[inline]
pub fn init_ui_tx(
    ui_tx: async_channel::Sender<UpdateUI>,
) -> Result<(), async_channel::Sender<UpdateUI>> {
    UI_TX.set(ui_tx)
}

pub struct ToastButton {
    pub name: &'static str,
    pub action: Box<dyn Fn() + Send + 'static>,
}
#[must_use = "Use `.send` or `.send_with` to send through the channel"]
pub enum UpdateUI {
    PlayerState {
        playing: bool,
        interactive: bool,
    },
    /// Current song time in milliseconds
    PlayerTime {
        time: Option<u64>,
    },
    /// Updates the song info displayed in the UI to the given item (use `Stopper` to reset)
    SongInfo {
        item: QueueItem,
    },
    /// Replaces the UI song queue with a new one, with the playing index as the second argument
    SetQueue {
        queue: Box<[QueueItem]>,
        playing_index: usize,
    },
    /// Updates the playing song index and redraws the queue
    SetQueueIndex(usize),
    /// Recenters the queue interface scroll position to keep the same items in view
    /// Use before changing the playing song index to the same value as used here
    RecenterQueue(isize),
    /// Redraws the current queue
    RedrawQueue,
    /// Exits queue selection mode if currently active
    ExitQueueSelection,
    /// Opens the subpage for the queue song at the given index
    OpenQueueSubpage(usize),
    /// Attempts to correct the queue subpage item index if the subpage item and index are
    /// inconsistent with the current queue, or closes the subpage if the item cannot be found
    ///
    /// Note: The UI queue must be updated first
    ValidateQueueSubpageIndex,
    /// Closes the subpage if it is open
    CloseQueueSubpage,
    /// Informs the UI of the new shuffle mode (so icons can be updated)
    Shuffle(bool),
    /// Informs the UI of the new repeat mode (so icons can be updated)
    Repeat(bool),

    /// Updates the directory list on the settings page
    SetLibraryDirs(Vec<String>),
    /// Updates the library songs
    SetLibrarySongs(Songs),
    /// Updates the library albums
    SetLibraryAlbums(Albums),
    /// Updates the library artists
    SetLibraryArtists(Artists),

    /// Assigns the library 'Songs' page UI artwork for the item at `index`, if loaded on `song`
    LibrarySongLoaded {
        index: usize,
        song: SharedSong,
    },
    /// Assigns the library 'Albums' page UI artwork for the item at `index`, if loaded on `song`
    /// The `song` field is where the info will be read from (usually the first song on the album)
    LibraryAlbumLoaded {
        index: usize,
        song: SharedSong,
    },
    /// Assigns the queue UI song info for the item at `index`, if loaded on `item`
    QueueInfoLoaded {
        index: usize,
        item: QueueItem,
    },
    /// Assigns the artwork for the queue item at `index`, if loaded on `song`
    QueueArtworkLoaded {
        index: usize,
        song: SharedSong,
    },
    /// Assigns the artwork for the album page page at `index`, if loaded on `song`
    /// The `song` field is the song the info will be read from (usually first song)
    AlbumPageLoaded {
        index: usize,
        song: SharedSong,
    },

    /// Opens the library song page for the item at the given index
    SongPageByIndex(usize),
    // Maybe `dyn Fn() -> Vec<QueueItem>` would be more useful?
    // Or `Vec<QueueItem>` directly, which would also remove the
    // need for the second field
    /// Opens a song page, with the following arguments:
    /// (index: `usize`, song: `SharedSong`, a closure returning the queue for starting playback)
    SongPage(Box<(usize, SharedSong, Box<dyn ToQueue + Send>)>),
    /// Opens an album page using a `SharedAlbum`
    AlbumPage(SharedAlbum),
    /// Opens an album page using a `SharedArtist`
    ArtistPage(SharedArtist),

    /// Focuses the 'Library' tab
    FocusLibrary,
    /// Focuses the 'Playing' tab
    FocusPlaying,
    /// Focuses the 'Settings' tab
    FocusSettings,
    /// Opens or closes the bottom sheet overlay
    OpenSheet(bool),
    /// Sets whether the sheet can be closed or not
    CanCloseSheet(bool),

    /// Runs a `gio` action
    RunAction(&'static str),
    /// Shows a progress bar with the specified progress value, or hides it
    Progress(Option<f64>),
    /// Displays the message as a toast notification, with an optional button
    Notification(String, Option<Box<ToastButton>>),
    /// Dismisses all visible toast notifications
    DismissNotifications,

    /// Closes the program, or shows a toast beforehand so the user may cancel if the overlay is open
    ScheduledShutdown,
    /// Causes the channel to ignore any further requests (but does not close it)
    Uninit,

    /// Displays an error message informing the user that a component has crashed
    CrashNotice(String),
}
impl UpdateUI {
    /// Sends the `UpdateUI` request through the UI channel
    ///
    /// # Safety
    /// Do not call before `init_channels()` (same as `ui_tx()`)
    #[inline]
    pub fn send(self) {
        let _ = ui_tx().send_blocking(self);
    }
    /// Sends the `UpdateUI` request using the given `sender`
    #[inline]
    pub fn send_with(self, sender: &async_channel::Sender<UpdateUI>) {
        let _ = sender.send_blocking(self);
    }
}

/// Shows the 'Playing' tab in the UI
pub fn show_queue() {
    let ui_tx = ui_tx();
    UpdateUI::FocusPlaying.send_with(ui_tx);

    // NOTE: This will not close the lyrics page, if open
    UpdateUI::CloseQueueSubpage.send_with(ui_tx);

    // IDEA: Also scroll to a specified item in the queue

    // Re-open the overlay in case it was closed
    UpdateUI::OpenSheet(true).send_with(ui_tx);
}
