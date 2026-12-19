// IDEA: Could `GIO` be used instead of the `mpris-server` crate?

use gtk::glib;
use mpris_server::{self, LoopStatus, Metadata, PlaybackStatus, zbus};
use std::sync::OnceLock;

use crate::about;
use crate::player::PlayerRequest;
use crate::ui::UpdateUI;

static MPRIS_TX: OnceLock<async_channel::Sender<UpdateMPRIS>> = OnceLock::new();
/// Returns the channel sender for sending requests to the MPRIS interface using `UpdateMPRIS`
///
/// # Safety
/// Causes undefined behavior if called before `init_channels`
#[inline]
pub fn mpris_tx() -> &'static async_channel::Sender<UpdateMPRIS> {
    // SAFETY: `init_channels` runs in `Application::run`, before starting any threads
    unsafe { MPRIS_TX.get().unwrap_unchecked() }
}
/// Initializes the mpris channel sender accessed through `mpris_tx()`
///
/// # Errors
/// The function returns an error if `MPRIS_TX` has already been initialized
#[inline]
pub fn init_mpris_tx(
    mpris_tx: async_channel::Sender<UpdateMPRIS>,
) -> Result<(), async_channel::Sender<UpdateMPRIS>> {
    MPRIS_TX.set(mpris_tx)
}

#[must_use = "Use `.send` to send through the channel"]
pub enum UpdateMPRIS {
    SongInfo(Option<Metadata>),
    PlayState(bool),
    Shuffle(bool),
    Repeat(bool),
}
impl UpdateMPRIS {
    /// Sends the `UpdateMPRIS` request through the UI channel
    ///
    /// # Safety
    /// Do not call before `init_channels()` (same as `mpris_tx()`)
    #[inline]
    pub fn send(self) {
        let _ = mpris_tx().send_blocking(self);
    }
}

/// Creates the MPRIS interface and updates it
///
/// # Errors
/// Propagates any errors from the `mpris-server` crate
/// during initialization and when updating the metadata
pub async fn controller(rx: async_channel::Receiver<UpdateMPRIS>) -> zbus::Result<()> {
    let mpris_player = mpris_server::Player::builder(about::APP_ID)
        .desktop_entry(about::APP_ID)
        .identity(about::APP_NAME)
        .can_play(true)
        .can_pause(true)
        .can_go_previous(true)
        .can_go_next(true)
        .can_raise(true)
        .can_quit(true)
        .build()
        .await?;

    mpris_player.connect_play_pause(|_| PlayerRequest::TogglePlay(None).send());
    mpris_player.connect_previous(|_| PlayerRequest::SkipPrevious.send());
    mpris_player.connect_next(|_| PlayerRequest::SkipNext.send());
    mpris_player.connect_quit(|_| UpdateUI::RunAction("app.quit").send());
    mpris_player.connect_raise(|_| UpdateUI::RunAction("app.show_window").send());

    glib::spawn_future_local(mpris_player.run());

    loop {
        #[allow(clippy::missing_panics_doc, reason = "MPRIS_TX keeps the channel open")]
        match rx.recv().await.unwrap() {
            UpdateMPRIS::SongInfo(Some(metadata)) => {
                mpris_player.set_metadata(metadata).await?;
                mpris_player.set_can_play(true).await?;
            }
            UpdateMPRIS::SongInfo(None) => mpris_player.set_can_play(false).await?,
            UpdateMPRIS::PlayState(playing) => {
                mpris_player
                    .set_playback_status(match playing {
                        true => PlaybackStatus::Playing,
                        false => PlaybackStatus::Paused,
                    })
                    .await?;
            }
            UpdateMPRIS::Shuffle(shuffle) => mpris_player.set_shuffle(shuffle).await?,
            UpdateMPRIS::Repeat(repeat) => {
                mpris_player
                    .set_loop_status(match repeat {
                        true => LoopStatus::Playlist,
                        false => LoopStatus::None,
                    })
                    .await?;
            }
        }
    }
}
