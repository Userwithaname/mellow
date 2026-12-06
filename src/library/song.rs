use core::error::Error;
use core::sync::atomic::{AtomicBool, Ordering};
use gdk::{gdk_pixbuf::Pixbuf, prelude::*};
use gtk::{gdk, gio, glib};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::sync::{TryLockError, TryLockResult};
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::file::TaggedFile;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;

use crate::library::lyrics::Lyrics;
use crate::library::song_rating::{Ratable, SongRating};
use crate::library::tag_list::{Taggable, Tags};
use crate::library::unload_unused::{UnloadUnused, UsedBy};
use crate::library::{Album, SharedAlbum, tag_list};
use crate::util::fs::{cache_dir, visit_dir, write_file_create_dir_all};
use crate::util::hint::cold;
use crate::util::sequential_tasks::sequential_tasks;
use crate::util::{deserialize, deserialize_list, serialize, serialize_list};

pub static ENABLE_THUMBNAIL_CACHE: AtomicBool = AtomicBool::new(false);

pub struct Song {
    album: Mutex<Option<SharedAlbum>>,
    pub path: PathBuf,
    info: RwLock<Option<SongInfo>>,
    user_info: Mutex<UserSongInfo>,
    detailed_info: RwLock<Option<DetailedSongInfo>>,
    thumbnail: RwLock<UnloadUnused<gdk::Texture>>,
}

pub type SharedSong = Arc<Song>;
impl Ratable for SharedSong {
    fn get_rating(&self) -> SongRating {
        self.user().rating
    }
    fn set_rating(&self, rating: SongRating) {
        Song::set_rating(self, rating);
    }
}
impl Taggable for SharedSong {
    fn get_tags(&self) -> Box<[String]> {
        self.user().tags().into()
    }
    fn add_tag(&self, tag: &str) {
        self.user().add_tag(
            tag,
            &mut (self.album.lock().unwrap().as_ref())
                .unwrap() // Panic if `album` is not assigned on `self`
                .lock()
                .unwrap(),
        );
    }
    fn remove_tag(&self, tag: &str) {
        self.user().remove_tag(
            tag,
            &mut (self.album.lock().unwrap().as_ref())
                .unwrap() // Panic if `album` is not assigned on `self`
                .lock()
                .unwrap(),
        );
    }
    fn has_tag(&self, tag: &str) -> bool {
        self.user().tags.find(tag).is_ok()
    }
}

// TODO: Improve naming of info functions now that `SongInfoLoader` is gone

impl Song {
    /// Constructs a new `SharedSong` from a file path
    #[inline]
    #[must_use]
    pub fn from_path(path: PathBuf) -> SharedSong {
        Arc::new(Song {
            album: Mutex::new(None),
            path,
            info: RwLock::new(None),
            user_info: Mutex::new(UserSongInfo::new()),
            detailed_info: RwLock::new(None),
            thumbnail: RwLock::new(UnloadUnused::default()),
        })
    }

    /// Returns a `String` containing serialized song info,
    /// which can be used with the `deserialize()` method
    ///
    /// If the song info is not loaded, only the user info
    /// is serialized
    ///
    /// # Panics
    /// Panics if the song path is not valid UTF-8
    #[inline]
    #[must_use]
    pub fn serialize(&self) -> String {
        let path = self.path.to_str().unwrap();
        let user_info = self.user();
        let tags = serialize_list(user_info.tags());
        match *self.inspect_basic() {
            Some(ref info) => serialize! {
                path => "path",
                info.title => "title",
                info.album => "album",
                info.artist => "artist",
                info.album_artist => "album_artist",
                info.track => "track",
                info.disc => "disc",
                info.year => "year",
                info.duration_ms => "duration",
                user_info.added => "added",
                user_info.modified => "modified",
                user_info.play_count => "play_count",
                user_info.rating => "rating",
                tags => "tags",
            },
            None => serialize! {
                path => "path",
                user_info.added => "added",
                0 => "modified",
                user_info.play_count => "play_count",
                user_info.rating => "rating",
                tags => "tags",
            },
        }
    }

    /// Constructs a new `SharedSong` from the serialized `data`
    ///
    /// At the minimum, a non-empty `path` field must be present within `data`,
    /// otherwise this function returns an error
    ///
    /// To support upgrading from versions 0.2.2 or older, the `uri` field is
    /// allowed as a substitute for `path`, which the library will then convert
    /// to a proper `path`. If both fields are present, `uri` takes precedence.
    ///
    /// Returns `None` if neither `path` nor `uri` field is present in the `data`
    #[inline]
    #[must_use]
    pub fn deserialize(data: &str) -> Option<SharedSong> {
        let mut path = "";
        let mut info = SongInfo::default();
        let mut user_info = UserSongInfo::default();

        deserialize! {
            data => {
                "path"<str> => path,
                "uri"<str> => path, // COMPAT: Support for loading <= 0.2.2 `songs` file
                "title"<String> => info.title,
                "album"<String> => info.album,
                "artist"<String> => info.artist,
                "album_artist"<String> => info.album_artist,
                "track"<?> => info.track,
                "disc"<?> => info.disc,
                "year"<?> => info.year,
                "duration"<?> => info.duration_ms,
                "added"<?> => user_info.added,
                "modified"<?> => user_info.modified,
                "play_count"<?> => user_info.play_count,
                "rating"<?> => user_info.rating,
                "tags"<[?String]> => user_info.tags,
            }
        }

        if path.is_empty() {
            return cold(None);
        }

        Some(Arc::new(Song {
            album: Mutex::new(None),
            path: PathBuf::from(path),
            info: RwLock::new(match user_info.modified {
                0 => cold(None),
                _ => Some(info),
            }),
            user_info: Mutex::new(user_info),
            detailed_info: RwLock::new(None),
            thumbnail: RwLock::new(UnloadUnused::default()),
        }))
    }

    /// Returns the song file URI, which can be used by `GStreamer`
    #[inline]
    #[must_use]
    pub fn get_uri(&self) -> glib::GString {
        gio::File::for_path(&self.path).uri()
    }

    /// Returns the assigned album's `MutexGuard`
    /// The value can be `None` if the song is not part of the library.
    ///
    /// # Panics
    /// This function panics if the `album`'s `Mutex` is poisoned
    #[inline]
    pub fn get_album(&self) -> MutexGuard<'_, Option<SharedAlbum>> {
        #[cfg(feature = "verbose-warnings")]
        if self.album.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `Song::get_album`");
        }
        self.album.lock().unwrap()
    }

    /// Sets `self.album` to the given `album`
    ///
    /// # Panics
    /// This function panics if the `album`'s `Mutex` is poisoned
    #[inline]
    pub fn set_album(&self, album: Option<SharedAlbum>) {
        #[cfg(feature = "verbose-warnings")]
        if self.album.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `Song::set_album`");
        }
        *self.album.lock().unwrap() = album;
    }

    /// Returns `true` if this song is accessible from the library
    ///
    /// # Panics
    /// The function panics if the `album`'s `Mutex` is poisoned
    #[inline]
    #[must_use]
    pub fn is_within_library(&self) -> bool {
        self.get_album().is_some()
    }

    /// Returns `true` if `self` and `other` are likely to be duplicates of each other
    ///
    /// - For accurate matching, song info on both `Song`s is expected to be loaded prior
    ///   (they are compared using the `PartialEq` trait implementation on `SongInfo`)
    /// - If either song info is not loaded, the result is only `true` if the two `Song`s
    ///   point to the exact same file
    #[inline]
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        if let (Some(own_info), Some(other_info)) =
            (&*self.inspect_basic(), &*other.inspect_basic())
        {
            own_info == other_info
        } else {
            self.path == other.path
        }
    }

    /// Returns the hash of `self.path`, used for thumbnail files
    #[inline]
    #[must_use]
    pub fn path_hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.path.hash(&mut hasher);
        hasher.finish()
    }
    /// Returns this song's thumbnail file path
    #[inline]
    #[must_use]
    pub fn thumbnail_file_path(&self) -> String {
        [cache_dir(), "thumbnails/", &self.path_hash().to_string()].concat()
    }
    /// Returns the song filename, including the file extestion
    ///
    /// # Panics
    /// The function panics if the filename is not valid UTF-8
    #[inline]
    #[must_use]
    pub fn filename(&self) -> String {
        self.path.file_name().map_or_else(
            || String::from("Unknown"),
            |f| f.to_str().unwrap().to_owned(),
        )
    }
    /// Determines a fallback title using the filename
    #[inline]
    #[must_use]
    fn fallback_title(&self) -> String {
        (self.filename().rsplit_once('.')).map_or(String::new(), |name| name.0.to_owned())
    }
    /// Last known modification time (Unix format); compare with
    /// `file_modification_time()` to detect modifications
    ///
    /// # Panics
    /// The function panics if the user info `Mutex` is poisoned
    #[must_use]
    pub fn known_modification_time(&self) -> u64 {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `known_modification_time`");
        }
        self.user_info.lock().unwrap().modified
    }
    /// Returns the song file modification time, or returns the value
    /// from `fallback` if the modification time is unavailable
    ///
    /// # Panics
    /// Panics if the file modification time is earlier than `UNIX_EPOCH`
    #[inline]
    #[must_use]
    pub fn file_modification_time<F: FnOnce(&Self) -> u64>(&self, fallback: F) -> u64 {
        match self.path.metadata() {
            Ok(info) if let Ok(time) = info.modified() => {
                time.duration_since(UNIX_EPOCH).unwrap().as_secs()
            }
            _ => fallback(self),
        }
    }
    /// Updates the modification time to the current one from the file
    ///
    /// If the file modification time cannot be determined, the current
    /// system time is used instead
    ///
    /// # Panics
    /// The function panics if the user info `Mutex` is poisoned. May
    /// also panic if either the file modification time or system time
    /// is earlier than `UNIX_EPOCH`
    pub fn update_modification_time(&self) {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `update_modification_time`");
        }
        self.user_info.lock().unwrap().modified = self.file_modification_time(|_| {
            (SystemTime::now().duration_since(UNIX_EPOCH).unwrap()).as_secs()
        });
    }

    /// Returns the user song info `MutexGuard`
    ///
    /// # Panics
    /// The function panics if the user info `Mutex` is poisoned
    #[inline]
    pub fn user(&self) -> MutexGuard<'_, UserSongInfo> {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `user`");
        }
        self.user_info.lock().unwrap()
    }

    /// Increases the play count by 1
    ///
    /// # Panics
    /// The function panics if the user info `Mutex` is poisoned
    pub fn played(&self) {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `played`");
        }
        self.user_info.lock().unwrap().play_count += 1;
    }

    /// Decreases the play count by 1
    ///
    /// # Panics
    /// The function panics if the user info `Mutex` is poisoned
    pub fn deduct_played(&self) {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `deduct_played`");
        }
        self.user_info.lock().unwrap().play_count -= 1;
    }

    /// Sets the song rating
    ///
    /// # Panics
    /// The function panics if the user info or the album `Mutex` is poisoned
    #[inline]
    pub fn set_rating(&self, rating: SongRating) {
        #[cfg(feature = "verbose-warnings")]
        if self.user_info.try_lock().is_err() {
            eprintln!("Note: Blocking on mutex lock for `set_rating`");
        }
        self.user_info.lock().unwrap().rating = rating;
    }

    /// Returns the basic song info if loaded, but does not load it
    ///
    /// Note: This function may block the current thread if the song
    /// info is already being loaded elsewhere; if this is not desired,
    /// use `try_inspect_basic` instead
    ///
    /// # Panics
    /// The function panics if the basic info `RwLock` is poisoned
    #[inline]
    pub fn inspect_basic(&self) -> RwLockReadGuard<'_, Option<SongInfo>> {
        #[cfg(feature = "verbose-warnings")]
        if self.info.try_read().is_err() {
            eprintln!(
                "Note: Blocking on read lock for `inspect_basic` (would `try_inspect_basic` make sense here?)"
            );
        }
        self.info.read().unwrap()
    }
    /// Returns the basic song info if accessible without blocking
    /// the current thread, but does not load it
    ///
    /// # Errors
    /// The function errors if the `RwLock` is currently busy
    #[inline]
    pub fn try_inspect_basic(&self) -> TryLockResult<RwLockReadGuard<'_, Option<SongInfo>>> {
        self.info.try_read()
    }
    /// Loads the basic song info unless it is already loaded
    ///
    /// # Panics
    /// The function panics if the basic info `RwLock` is poisoned
    #[inline]
    pub fn load_basic(&self) {
        #[cfg(feature = "verbose-warnings")]
        if self.info.try_read().is_err() {
            eprintln!(
                "Note: Blocking on read lock for `load_basic` (would `try_load_basic` make sense here?)"
            );
        }
        if self.info.read().unwrap().is_none() {
            drop(self.assign_basic());
        }
    }
    /// Loads the basic song info if needed and runs the given closure
    ///
    /// # Panics
    /// The function panics if the basic info `RwLock` is poisoned
    #[inline]
    pub fn load_basic_and<O, F: FnOnce(&SongInfo) -> O>(&self, f: F) -> O {
        #[cfg(feature = "verbose-warnings")]
        if self.info.try_read().is_err() {
            eprintln!("Note: Blocking on read lock for `load_basic_and`");
        }
        if let Some(info) = self.info.read().unwrap().as_ref() {
            return f(info);
        }
        match *RwLockWriteGuard::downgrade(self.assign_basic()) {
            Some(ref info) => f(info),
            // SAFETY: Assigned as `Some` in `assign_basic` with no way to acquire a write lock inbetween
            None => unsafe { core::hint::unreachable_unchecked() },
        }
    }
    /// Loads the detailed song info if it possible to do so without
    /// blocking the thread and is not already loaded
    ///
    /// # Errors
    /// Returns an error if the info cannot be accessed without blocking
    #[inline]
    pub fn try_load_basic(
        &self,
    ) -> Result<(), TryLockError<RwLockReadGuard<'_, Option<SongInfo>>>> {
        if self.info.try_read()?.is_none() {
            drop(self.assign_basic());
        }
        Ok(())
    }
    /// Loads the basic song info and assigns it to `self.info` as
    /// the `Some` variant, then returns its `RwLockWriteGuard`
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    fn assign_basic(&self) -> RwLockWriteGuard<'_, Option<SongInfo>> {
        #[cfg(feature = "verbose-warnings")]
        if self.detailed_info.try_write().is_err() {
            eprintln!("Note: Blocking on write lock for `assign_basic`");
        }
        let mut info_writer = self.info.write().unwrap();
        // Warn if the info was already loaded by another
        // writer while waiting to acquire the write lock
        #[cfg(feature = "verbose-warnings")]
        if info_writer.is_some() {
            eprintln!("⚠️ Basic song info was already loaded ({:?})", self.path);
            return info_writer;
        }
        *info_writer = Some(self.basic_or_default());
        info_writer
    }
    /// Reads and returns the basic song info from file,
    /// or returns a fallback if unavailable
    #[inline]
    fn basic_or_default(&self) -> SongInfo {
        self.load_basic_from_file().unwrap_or_else(|e| {
            eprintln!("Problem loading tags (basic): {:?}: {e}", self.path);
            SongInfo {
                title: self.fallback_title(),
                ..SongInfo::default()
            }
        })
    }
    /// Unloads basic song info and returns the previous value
    ///
    /// # Panics
    /// The function panics if the basic info `RwLock` is poisoned
    #[inline]
    pub fn take_basic(&self) -> Option<SongInfo> {
        self.info.write().unwrap().take()
    }
    #[inline]
    fn load_basic_from_file(&self) -> Result<SongInfo, Box<dyn Error>> {
        self.update_modification_time();
        self.do_with_tags(|tagged, tag| {
            let properties = tagged.properties();
            SongInfo {
                title: tag.title().map_or_else(
                    || self.fallback_title(),
                    |title| match title.trim().is_empty() {
                        true => self.fallback_title(),
                        false => title.to_string(),
                    },
                ),
                album: tag.album().unwrap_or_default().to_string(),
                artist: tag.artist().unwrap_or_default().to_string(),
                album_artist: match tag.get_string(ItemKey::AlbumArtist) {
                    Some(album_artist) => album_artist.to_owned(),
                    None => tag.artist().unwrap_or_default().to_string(),
                },
                track: tag.track().unwrap_or_default(),
                disc: tag.disk().unwrap_or(1),
                year: tag.date().unwrap_or_default().year,
                #[allow(clippy::cast_possible_truncation)]
                duration_ms: properties.duration().as_millis() as u64,
            }
        })
    }

    /// Returns the detailed song info if loaded, but does not load it
    ///
    /// Note: This function may block the current thread if the song
    /// info is already being loaded elsewhere; if this is not desired,
    /// use `try_inspect_detailed` instead
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    pub fn inspect_detailed(&self) -> RwLockReadGuard<'_, Option<DetailedSongInfo>> {
        #[cfg(feature = "verbose-warnings")]
        if self.detailed_info.try_read().is_err() {
            eprintln!(
                "Note: Blocking on read lock for `inspect_detailed` (would `try_inspect_detailed` make sense here?)"
            );
        }
        self.detailed_info.read().unwrap()
    }
    /// Returns the basic song info if accessible without blocking
    /// the current thread, but does not load it
    ///
    /// # Errors
    /// The function errors if the `RwLock` is currently busy
    #[inline]
    pub fn try_inspect_detailed(
        &self,
    ) -> TryLockResult<RwLockReadGuard<'_, Option<DetailedSongInfo>>> {
        self.detailed_info.try_read()
    }
    /// Loads the detailed song info unless it is alrealy loaded
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    pub fn load_detailed(&self) {
        if self.detailed_info.read().unwrap().is_none() {
            drop(self.assign_detailed());
        }
    }
    /// Loads the detailed song info if needed and runs the given closure
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    pub fn load_detailed_and<O, F: FnOnce(&DetailedSongInfo) -> O>(&self, f: F) -> O {
        #[cfg(feature = "verbose-warnings")]
        if self.detailed_info.try_read().is_err() {
            eprintln!("Note: Blocking on read lock for `load_detailed_and`");
        }
        if let Some(info) = self.detailed_info.read().unwrap().as_ref() {
            return f(info);
        }
        match *RwLockWriteGuard::downgrade(self.assign_detailed()) {
            Some(ref info) => f(info),
            // SAFETY: Assigned as `Some` in `assign_detailed` with no way to acquire a write lock inbetween
            None => unsafe { core::hint::unreachable_unchecked() },
        }
    }
    /// Loads the detailed song info and assigns it to `self.detailed`
    /// as the `Some` variant, then returns its `RwLockWriteGuard`
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    fn assign_detailed(&self) -> RwLockWriteGuard<'_, Option<DetailedSongInfo>> {
        let mut info_writer = self.detailed_info.write().unwrap();
        // Warn if the info was already loaded by another
        // writer while waiting to acquire the write lock
        #[cfg(feature = "verbose-warnings")]
        if info_writer.is_some() {
            eprintln!("⚠️ Detailed song info was already loaded ({:?})", self.path);
            return info_writer;
        }
        *info_writer = Some(self.detailed_or_default());
        info_writer
    }
    /// Attempts to read detailed info from tags and returns it,
    /// or returns a default value if it cannot
    ///
    /// # Panics
    /// Panics if the file path is not valid UTF-8
    #[inline]
    fn detailed_or_default(&self) -> DetailedSongInfo {
        let file_path = self.path.to_str().unwrap();
        match self.do_with_tags(|_, tags| Self::load_detailed_from_tags(tags, file_path)) {
            Ok(Ok(result)) => result,
            Err(e) | Ok(Err(e)) => {
                eprintln!("Problem loading tags (detailed): {:?}: {e}", self.path);
                DetailedSongInfo {
                    lyrics: Lyrics::default(),
                    // Use the thumbnail if available in cache (for temporarily missing files)
                    artwork: self.read_thumbnail_from_disk().unwrap_or_default(),
                }
            }
        }
    }
    /// Unloads detailed song info
    ///
    /// # Panics
    /// The function panics if the detailed info `RwLock` is poisoned
    #[inline]
    pub fn unload_detailed(&self) {
        #[cfg(feature = "verbose-warnings")]
        if self.detailed_info.try_write().is_err() {
            eprintln!(
                "Note: Blocking on write lock for `unload_detailed` (would `try_unload_detailed` make sense here?)"
            );
        }
        *self.detailed_info.write().unwrap() = None;
    }
    /// Unloads detailed song info if the write lock can be
    /// obtained without blocking, or does nothing otherwise
    #[inline]
    pub fn try_unload_detailed(&self) {
        if let Ok(mut detailed_info) = self.detailed_info.try_write() {
            *detailed_info = None;
        }
    }

    /// Opens this `Song`s file using the `lofty` crate and runs the
    /// given closure for accessing its tags. Returns the closure's
    /// output in the `Ok` variant if successful.
    ///
    /// # Errors
    /// Returns an error if tag loading fails
    #[inline]
    fn do_with_tags<F: FnOnce(&TaggedFile, &Tag) -> O, O>(
        &self,
        f: F,
    ) -> Result<O, Box<dyn Error>> {
        let tagged = Probe::open(&self.path)?.read()?;
        match tagged.primary_tag().or_else(|| tagged.first_tag()) {
            Some(tag) => Ok(f(&tagged, tag)),
            None => Err("No tags found")?,
        }
    }

    #[inline]
    fn load_detailed_from_tags(
        tag: &lofty::tag::Tag,
        path: &str,
    ) -> Result<DetailedSongInfo, Box<dyn Error>> {
        Ok(DetailedSongInfo {
            artwork: {
                let mut artwork_from_file: Option<gdk::Texture> = None;
                let _ = visit_dir(&Path::new(path.rsplit_once('/').unwrap().0), &mut |file| {
                    if let Some(file) = file.to_str()
                        && (file.rsplit_once('/'))
                            .is_some_and(|(_, filename)| filename.starts_with("cover."))
                        && let Ok(mut thumbnail_file) = fs::File::open(file)
                    {
                        let mut buffer = Vec::new();
                        thumbnail_file.read_to_end(&mut buffer).unwrap();
                        if let Ok(texture) = gdk::Texture::from_bytes(&glib::Bytes::from(&*buffer))
                        {
                            artwork_from_file = Some(texture);
                            return true;
                        }
                    }
                    false
                });
                // IDEA: Compare resolutions and average colors of the two artworks to see if
                // they differ, and pick the best one (for average colors, the logic could be
                // factored out from the `settings_page`)
                if let Some(from_file) = artwork_from_file {
                    // FIX: Artwork image may differ from existing thumbnail cache; the
                    // modification times check may need to consider the image file as well
                    Some(from_file)
                } else if let Some(picture) = tag.pictures().first()
                    && let Ok(from_tags) =
                        gdk::Texture::from_bytes(&glib::Bytes::from(picture.data()))
                {
                    Some(from_tags)
                } else {
                    None
                }
            },
            lyrics: Lyrics::try_parse_synced(
                fs::read_to_string([path.rsplit_once('.').unwrap().0, ".lrc"].concat())
                    .unwrap_or_else(move |_| {
                        match tag.get_string(ItemKey::Lyrics) {
                            Some(lyrics) => lyrics,
                            None => tag.get_string(ItemKey::UnsyncLyrics).unwrap_or_default(),
                        }
                        .to_owned()
                    }),
            ),
        })
    }

    /// Returns the thumbnail without loading it first
    ///
    /// If the returned inner value is `None`, the thumbnail is either
    /// not currently loaded, or it is unavailable for this song
    ///
    /// # Panics
    /// The function panics if the thumbnail `RwLock` is poisoned
    #[inline]
    pub fn inspect_thumbnail(&self) -> RwLockReadGuard<'_, UnloadUnused<gdk::Texture>> {
        #[cfg(feature = "verbose-warnings")]
        if self.thumbnail.try_read().is_err() {
            println!(
                "Note: Blocking on read lock for `inspect_thumbnail` (would `try_inspect_thumbnail` make sense here?)"
            );
        }
        self.thumbnail.read().unwrap()
    }
    /// Returns the thumbnail if accessible without blocking the
    /// current thread, but does not load it
    ///
    /// If the returned inner value of the `Ok` variant is `None`,
    /// the thumbnail is either not currently loaded, or it is
    /// unavailable for this song
    ///
    /// # Errors
    /// The function errors if the `RwLock` is currently busy
    #[inline]
    pub fn try_inspect_thumbnail(
        &self,
    ) -> TryLockResult<RwLockReadGuard<'_, UnloadUnused<gdk::Texture>>> {
        self.thumbnail.try_read()
    }
    /// Marks the thumbnail as unused by `unused_by`, and unloads it if
    /// there are no more uses
    ///
    /// # Panics
    /// The function panics if the thumbnail `RwLock` is poisoned
    #[inline]
    pub fn mark_thumbnail_unused_by(&self, used_by: UsedBy) {
        self.thumbnail.write().unwrap().mark_unused_by(used_by);
    }
    /// Unconditionally unloads the song's thumbnail from this `Song`
    /// (In most cases, `mark_thumbnail_unused_by` should be preferred)
    ///
    /// # Panics
    /// The function panics if the thumbnail `RwLock` is poisoned
    #[inline]
    pub fn unload_thumbnail(&self) {
        self.thumbnail.write().unwrap().unload_value();
    }
    /// Unloads the song's thumbnail from this `Song` and removes it from disk
    ///
    /// # Panics
    /// The function panics if the thumbnail `RwLock` is poisoned
    #[inline]
    pub fn invalidate_thumbnail(&self) {
        let _ = fs::remove_file(self.thumbnail_file_path());
        self.thumbnail.write().unwrap().unload_value();
    }
    /// Reads the song's thumbnail from disk and returns it in the
    /// `Ok(Some)` variant if available. If the thumbnail file could
    /// not be loaded (such as when it is empty), an `Ok(None)` value
    /// is returned.
    ///
    /// # Errors
    /// Returns an error if the thumbnail file could not be read
    #[inline]
    fn read_thumbnail_from_disk(&self) -> Result<Option<gdk::Texture>, Box<dyn Error>> {
        let mut thumbnail_file = fs::File::open(self.thumbnail_file_path())?;
        let mut buffer = Vec::new();
        thumbnail_file.read_to_end(&mut buffer)?;
        Ok(gdk::Texture::from_bytes(&glib::Bytes::from(&*buffer)).ok())
    }
}

pub trait SharedSongExt {
    fn load_thumbnail(
        &self,
        used_by: UsedBy,
        keep_detailed: bool,
    ) -> RwLockReadGuard<'_, UnloadUnused<gdk::Texture>>;
    fn create_thumbnail(&self, keep_detailed: bool) -> Option<gdk::Texture>;
}
impl SharedSongExt for SharedSong {
    /// Loads the thumbnail or creates it if necessary
    ///
    /// Note that creating a thumbnail will load the detailed info
    /// as well; the `keep_detailed` argument controls whether this
    /// should be kept, or unloaded afterwards if artwork is not in
    /// use elsewhere
    ///
    /// The returned reader either contains the thumbnail, or remains
    /// unassigned if the thumbnail could not be loaded from the file
    ///
    /// # Panics
    /// The function panics if the thumbnail `RwLock` is poisoned
    #[inline]
    fn load_thumbnail(
        &self,
        used_by: UsedBy,
        keep_detailed: bool,
    ) -> RwLockReadGuard<'_, UnloadUnused<gdk::Texture>> {
        #[cfg(feature = "verbose-warnings")]
        if self.thumbnail.try_read().is_err() {
            println!("Note: Blocking on read lock for `load_thumbnail`");
        }
        let thumbnail_reader = self.thumbnail.read().unwrap();
        match **thumbnail_reader {
            Some(_) => return thumbnail_reader,
            None => drop(thumbnail_reader),
        }

        #[cfg(feature = "verbose-warnings")]
        if self.thumbnail.try_write().is_err() {
            println!("Note: Blocking on write lock for `load_thumbnail`");
        }
        let mut thumbnail_writer = self.thumbnail.write().unwrap();
        let thumbnail = match self.read_thumbnail_from_disk() {
            Ok(thumbnail) => thumbnail,
            Err(_) => 'new_thumbnail: {
                let thumbnail = self.create_thumbnail(keep_detailed);
                if ENABLE_THUMBNAIL_CACHE.load(Ordering::Relaxed) && self.is_within_library() {
                    let thumbnail_bytes = match &thumbnail {
                        Some(thumbnail) => thumbnail.save_to_png_bytes(),
                        None if fs::exists(&self.path).unwrap_or(false) => glib::Bytes::from(&[]),
                        None => break 'new_thumbnail None,
                    };
                    let song = Arc::clone(self);
                    let thumbnail_file_path = self.thumbnail_file_path();
                    thumbnail_writer.mark_used_by(UsedBy::DiskIO);
                    sequential_tasks().run_in_queue(move || {
                        let _ = write_file_create_dir_all(thumbnail_file_path, thumbnail_bytes);
                        song.mark_thumbnail_unused_by(UsedBy::DiskIO);
                    });
                }
                thumbnail
            }
        };
        thumbnail_writer.set_value(thumbnail, used_by);
        RwLockWriteGuard::downgrade(thumbnail_writer)
    }
    /// Returns a downscaled version of the detailed artwork
    fn create_thumbnail(&self, keep_detailed: bool) -> Option<gdk::Texture> {
        let Some(artwork) = self.load_detailed_and(|detailed| detailed.artwork.clone()) else {
            if !keep_detailed {
                *self.detailed_info.write().unwrap() = None; // Also contains lyrics
            }
            return None;
        };
        if !keep_detailed && artwork.ref_count() == 2 {
            *self.detailed_info.write().unwrap() = None; // Unload artwork if not used elsewhere
        }

        let mut tex_dl = gdk::TextureDownloader::new(&artwork);
        tex_dl.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
        let (bytes, row_stride) = tex_dl.download_bytes();
        let pixbuf = Pixbuf::from_bytes(
            &bytes,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            true,
            8,
            artwork.width(),
            artwork.height(),
            row_stride as i32,
        )
        .scale_simple(
            256,
            (256.0 / artwork.intrinsic_aspect_ratio()) as i32,
            gtk::gdk_pixbuf::InterpType::Bilinear,
        )
        .unwrap();

        // FIX: `gdk::Texture::for_pixbuf` is deprecated
        // The documentation suggests using `glycin`, but it looks like it's
        // currently `async`-only (which would require a major refactor)
        Some(gdk::Texture::for_pixbuf(&pixbuf))
    }
}

pub struct SongInfo {
    pub title: String,
    pub album: String,
    pub artist: String,
    pub album_artist: String,
    pub track: u32,
    pub disc: u32,
    pub year: u16,
    pub duration_ms: u64,
}
#[derive(Clone, Debug)]
pub struct UserSongInfo {
    /// Time (in Unix format) when this file was first discovered by the library
    pub added: u64,
    /// Last known modification time (in Unix format).
    /// The maximum value (`!0`) is reserved for new files.
    pub modified: u64,
    /// How many times this song was played
    pub play_count: usize,
    /// User-assigned song rating
    pub rating: SongRating,
    /// User-assigned tags
    tags: Tags,
}
/// Fields which do not need to be held in memory at all times
pub struct DetailedSongInfo {
    // TODO: It would be more efficient to load the artwork and lyrics separately
    pub artwork: Option<gdk::Texture>,
    pub lyrics: Lyrics,
}

impl PartialEq for SongInfo {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
            && self.album == other.album
            && self.artist == other.artist
            && self.track == other.track
    }
}
impl Default for SongInfo {
    #[inline]
    fn default() -> Self {
        SongInfo {
            title: String::new(),
            album: String::new(),
            artist: String::new(),
            album_artist: String::new(),
            track: 0,
            disc: 1,
            year: 0,
            duration_ms: 0,
        }
    }
}

impl Default for UserSongInfo {
    /// Returns a default instance of `UserSongInfo`
    ///
    /// This is intended to be used as a placeholder when deserializing
    /// songs. If the file is new to the library, use `new` instead.
    #[inline]
    fn default() -> Self {
        Self {
            added: 0,
            modified: 0,
            play_count: 0,
            rating: SongRating::default(),
            tags: Tags::default(),
        }
    }
}
impl UserSongInfo {
    /// Returns a new instance of `UserSongInfo`
    ///
    /// This is intended to be used when constructing new song entries.
    /// For other usecases, `default` should be used instead.
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self {
            added: (SystemTime::now().duration_since(UNIX_EPOCH)).map_or(0, |time| time.as_secs()),
            modified: !0,
            ..Self::default()
        }
    }

    /// Returns the list of user-assigned tags for this song
    #[inline]
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Returns a mutable reference to this song's `Tags`
    #[inline]
    #[must_use]
    pub const fn tags_mut(&mut self) -> &mut Tags {
        &mut self.tags
    }

    /// Adds `tag` to the list of user-assigned tags
    /// and updates the album tags and global tag list
    #[inline]
    pub fn add_tag(&mut self, tag: &str, album: &mut Album) {
        if let Err(index) = self.tags.find(tag) {
            self.tags.get_mut().insert(index, tag.to_owned());
            tag_list::write_global_tags().add(tag);
            album.user_info.tags.add(tag);
        }
    }
    /// Removes `tag` from the list of user-assigned tags
    /// and updates the album tags and global tag list
    #[inline]
    pub fn remove_tag(&mut self, tag: &str, album: &mut Album) {
        if let Ok(index) = self.tags.find(tag) {
            tag_list::write_global_tags().remove(tag);
            self.tags.get_mut().remove(index);
            album.user_info.tags.remove(tag);
        }
    }

    /// Removes `tag` from the list of user-assigned tags and updates the album tags and
    /// global tag list. Ifthe tag previously existed, `if_exists` will run afterwards.
    pub fn remove_tag_and<F>(&mut self, tag: &str, album: &mut Album, if_exists: F)
    where
        F: FnOnce(&mut UserSongInfo, &mut Album),
    {
        if let Ok(index) = self.tags.find(tag) {
            tag_list::write_global_tags().remove(tag);
            self.tags.get_mut().remove(index);
            album.user_info.tags.remove(tag);
            if_exists(self, album);
        }
    }

    /// Copies info from `other` and merges into `self`:
    /// - Stars are averaged, or whichever one is non-zero is used
    /// - Marks `self` as favorite if either `self` or `other` is favorited
    /// - Play counts are set to the highest number of the two
    /// - Added/modified time is set to the earliest of the two
    /// - Tags missing from `self` are copied from `other`
    #[inline]
    pub fn merge_with(&mut self, other: &UserSongInfo) {
        self.rating.merge_with(&other.rating);
        self.added = self.added.min(other.added);
        self.modified = self.modified.min(other.modified);
        self.play_count = self.play_count.max(other.play_count);
        for tag in &*other.tags {
            if let Err(index) = self.tags.find(tag) {
                self.tags.get_mut().insert(index, tag.to_string());
            }
        }
    }
}
