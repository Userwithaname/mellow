use std::path::PathBuf;

use crate::ui::UpdateUI;

pub const FILE_SUPPORT: &[&str] = &[
    "flac", "m4a", "mp3", "aac", "ac3", "wav",
    // TODO: Ensure all listed formats work
    // Untested:
    "ape", "mpc", "ogg",
];

#[derive(Clone)]
pub struct LibraryConfig {
    pub(super) directories: Vec<PathBuf>,
}

impl LibraryConfig {
    /// Creates a new instance of `LibraryConfig` and assigns the provided `directories`
    #[inline]
    #[must_use]
    pub fn new(mut directories: Vec<PathBuf>) -> Self {
        directories.sort();
        let config = LibraryConfig { directories };
        UpdateUI::SetLibraryDirs(config.directories_string()).send();
        config
    }

    /// Returns the list of library directories
    #[inline]
    #[must_use]
    pub const fn directories(&self) -> &Vec<PathBuf> {
        &self.directories
    }

    /// Returns the list of library directories as `Vec<String>`
    ///
    /// # Panics
    /// Panics if `Path::to_str` conversion fails
    #[inline]
    #[must_use]
    pub fn directories_string(&self) -> Vec<String> {
        (self.directories.iter())
            .map(|dir| dir.to_str().unwrap().to_owned())
            .collect()
    }
}
