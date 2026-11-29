use std::sync::{Arc, Mutex};

use crate::library::song_rating::{Ratable, SongRating};
use crate::library::tag_list::{TagList, Taggable};
use crate::library::{SharedArtist, SharedSong, Song, SongInfo, ToQueue};
use crate::player::QueueItem;

// TODO: Save/load album info (such as ratings)

pub struct Album {
    pub(super) title: String,
    pub(super) year: u16,
    /// # Safety invariants
    /// Must never be empty (construct using `NewSharedAlbum::new_album`)
    pub(self) songs: AlbumSongs, // Private to ensure safety requirement
    pub(super) artist: SharedArtist,
    pub(super) user_info: UserAlbumInfo,
}

impl Album {
    /// Returns the album's title
    #[inline]
    #[must_use]
    pub const fn title(&self) -> &String {
        &self.title
    }
    /// Returns the album's release year
    #[inline]
    #[must_use]
    pub const fn year(&self) -> u16 {
        self.year
    }
    /// Returns a reference to the album songs
    #[inline]
    #[must_use]
    pub const fn songs(&self) -> &AlbumSongs {
        &self.songs
    }
    /// Adds a song to the list of album songs
    #[inline]
    pub fn add_song(&mut self, song: SharedSong, sort_info: &SongInfo) {
        for tag in song.user().tags() {
            self.user_info.tags.add(tag.clone());
        }
        match self.songs.find_album_song(sort_info) {
            Err(index) | Ok(index) => self.songs.insert(index, song),
        }
    }
    /// Returns a reference to the album's artist
    #[inline]
    #[must_use]
    pub const fn artist(&self) -> &SharedArtist {
        &self.artist
    }
    /// Returns a cloned `Arc` for the album's artist
    #[inline]
    #[must_use]
    pub fn artist_cloned(&self) -> SharedArtist {
        Arc::clone(&self.artist)
    }
    /// Returns a reference to the first song on the album
    #[inline]
    #[must_use]
    pub fn first_song(&self) -> &SharedSong {
        // SAFETY: An album with no songs cannot be constructed
        unsafe { self.songs.get_unchecked(0) }
    }

    #[inline]
    #[must_use]
    pub const fn user_info(&self) -> &UserAlbumInfo {
        &self.user_info
    }

    /// Loops through all album songs and returns the average rating,
    /// or returns `fallback` if no songs have a rating assigned. Songs
    /// with no rating assigned do not contribute to the average.
    #[inline]
    #[must_use]
    pub fn average_rating(&self, fallback: f64) -> f64 {
        let mut rating_total = 0.0;
        let mut num_songs = 0;
        for song in &self.songs {
            let rating = song.user().rating.stars();
            let contribution = (rating > 0) as usize;
            rating_total = (rating as f64).mul_add(contribution as f64, rating_total);
            num_songs += contribution;
        }
        match num_songs {
            0 => fallback,
            n => rating_total / n as f64,
        }
    }
    /// Loops through all album songs and returns the average rating,
    /// defaulting to `fallback` for songs which do not have a rating
    /// assigned
    #[inline]
    #[must_use]
    pub fn sort_rating(&self, fallback: f64) -> f64 {
        let mut rating_total = 0.0;
        for song in &self.songs {
            let rating = song.user().rating.as_raw();
            let contribution = (rating > 0) as u8;
            rating_total = (rating * contribution) as f64
                + fallback.mul_add((1 - contribution) as f64, rating_total);
        }
        rating_total / self.songs.len() as f64
    }
    /// Loops through all album songs and returns the average play count
    #[inline]
    #[must_use]
    pub fn average_play_count(&self) -> f64 {
        let mut play_count_total = 0;
        for song in &self.songs {
            play_count_total += song.user().play_count;
        }
        play_count_total as f64 / self.songs.len() as f64
    }

    /// Sets the rating of all songs on the album to `rating`
    pub fn rate_all_songs(&self, rating: SongRating) {
        for song in &self.songs {
            song.set_rating(rating);
        }
    }

    /// Adds the given tag to all album songs
    pub fn add_tag_to_songs(&mut self, tag: &str) {
        let songs = self.songs.clone(); // Borrow checker wasn't happy passing `&mut self`
        for song in songs {
            song.user().add_tag(tag.to_owned(), self);
        }
    }
    /// Removes the given tag from all album songs
    pub fn remove_tag_from_songs(&mut self, tag: &str) {
        let songs = self.songs.clone(); // Borrow checker wasn't happy passing `&mut self`
        for song in songs {
            song.user().remove_tag(tag, self);
        }
    }
}

impl ToQueue for Album {
    fn to_queue(&self) -> Vec<QueueItem> {
        self.songs.to_queue()
    }
}

pub struct UserAlbumInfo {
    pub tags: TagList,
    // IDEA: Keep the average/sort ratings and play counts in memory as well,
    // so that they can be passed onto `Artist` and used for sort/filter modes
}

impl UserAlbumInfo {
    #[inline]
    const fn new_with_tags(tags: TagList) -> UserAlbumInfo {
        UserAlbumInfo { tags }
    }
}

pub type SharedAlbum = Arc<Mutex<Album>>;
pub trait NewSharedAlbum {
    fn new_album(info: &SongInfo, song: SharedSong, artist: SharedArtist) -> SharedAlbum;
}
impl NewSharedAlbum for SharedAlbum {
    /// Creates and returns a new `SharedAlbum` using the provided arguments
    #[inline]
    fn new_album(info: &SongInfo, song: SharedSong, artist: SharedArtist) -> SharedAlbum {
        let mut tags = TagList::default();
        let user_song_info = song.user();
        let song_tags = user_song_info.tags();
        tags.inner_mut().reserve(song_tags.len());
        for tag in song_tags {
            tags.inner_mut().push((tag.to_string(), 1));
        }
        drop(user_song_info);

        Arc::new(Mutex::new(Album {
            title: info.album.clone(),
            year: info.year,
            songs: vec![song],
            artist,
            user_info: UserAlbumInfo::new_with_tags(tags),
        }))
    }
}

impl ToQueue for SharedAlbum {
    fn to_queue(&self) -> Vec<QueueItem> {
        self.lock().unwrap().to_queue()
    }
}

pub type AlbumSongs = Vec<Arc<Song>>;
pub trait SortedAlbumSongs {
    /// Returns `Ok(index)` if the item was found
    ///
    /// # Errors
    /// If the item was not found, the returned `Err(index)`
    /// can be used to insert the item to the proper position
    fn find_album_song(&self, info: &SongInfo) -> Result<usize, usize>;
}
impl SortedAlbumSongs for AlbumSongs {
    /// Looks for the song matching the `info` value and returns its index
    ///
    /// Note that the album and artist are not checked by this method, so
    /// it should be checked/ensured by the caller
    ///
    /// # Errors
    /// If the item was not found, the returned `Err(index)`
    /// can be used to insert the item to the proper position
    #[inline]
    fn find_album_song(&self, info: &SongInfo) -> Result<usize, usize> {
        self.binary_search_by(|song| {
            song.load_basic_and(|new_info| {
                (new_info.disc.cmp(&info.disc))
                    .then_with(|| new_info.track.cmp(&info.track))
                    .then_with(|| new_info.title.cmp(&info.title))
            })
        })
    }
}

impl Ratable for SharedAlbum {
    fn set_rating(&self, rating: SongRating) {
        self.lock().unwrap().rate_all_songs(rating);
    }
    fn get_rating(&self) -> SongRating {
        let album_locked = self.lock().unwrap();
        SongRating::new(
            (album_locked.average_rating(0.0).round() as u8).min(5),
            album_locked.sort_rating(3.0) > 5.0,
        )
    }
}
impl Taggable for SharedAlbum {
    fn get_tags(&self) -> Box<[String]> {
        (self.lock().unwrap().user_info.tags.tag_names_owned()).collect()
    }
    fn add_tag(&self, tag: String) {
        self.lock().unwrap().add_tag_to_songs(&tag);
    }
    fn remove_tag(&self, tag: &str) {
        self.lock().unwrap().remove_tag_from_songs(tag);
    }
    fn has_tag(&self, tag: &str) -> bool {
        self.lock().unwrap().user_info.tags.find(tag).is_ok()
    }
}
