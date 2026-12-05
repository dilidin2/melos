//! Rust port of `AudioPlayer` (pygame mixer -> rodio).
//!
//! `play` blocks until the song finishes or is stopped; `stop`/`pause`/`resume`
//! may be called from another thread (shared state is `Arc`).
//!
//! The output sink can die at any time (PipeWire restart, headset unplug,
//! audio card loss): cpal's ALSA worker thread exits on
//! `DeviceNotAvailable` and the stream is dead until a new sink is opened.
//! The error callback sets `audio_dead`; `ensure_sink` recreates the sink on
//! the next `play` so the bot recovers without a restart.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rodio::{
    play as rodio_play, CpalError, CpalErrorKind, DeviceSinkBuilder, MixerDeviceSink, Player,
};

/// Audio playback.
pub struct AudioPlayer {
    /// The output sink, behind a `Mutex<Option<_>>` so it can be recreated
    /// after the device dies.
    device: Mutex<Option<MixerDeviceSink>>,
    /// Set by the stream's error callback when the device is lost.
    audio_dead: Arc<AtomicBool>,
    player: Arc<Mutex<Option<Player>>>,
    stop_event: Arc<AtomicBool>,
    is_playing: Arc<AtomicBool>,
    /// Last requested volume (0.0–1.0). Rodio creates a fresh `Player`
    /// (volume 1.0) for every song, so the level must be kept here and
    /// re-applied on each new song — mirroring pygame's channel-level
    /// `mixer.music.set_volume()`, which persists across tracks.
    current_volume: Mutex<f32>,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    /// Opens the system default output sink.
    pub fn new() -> Self {
        let audio_dead = Arc::new(AtomicBool::new(false));
        let device = Self::open_sink(audio_dead.clone())
            .expect("no audio output device available");
        Self {
            device: Mutex::new(Some(device)),
            audio_dead,
            player: Arc::new(Mutex::new(None)),
            stop_event: Arc::new(AtomicBool::new(false)),
            is_playing: Arc::new(AtomicBool::new(false)),
            current_volume: Mutex::new(1.0),
        }
    }

    /// Opens a sink on the default output device, wiring the error callback
    /// so a lost device sets `audio_dead`.
    fn open_sink(audio_dead: Arc<AtomicBool>) -> Result<MixerDeviceSink, String> {
        let builder = DeviceSinkBuilder::from_default_device().map_err(|e| e.to_string())?;
        builder
            .with_error_callback(move |err: CpalError| {
                match err.kind() {
                    // The ALSA worker thread exits on this error: the stream
                    // is permanently dead until a new sink is opened.
                    CpalErrorKind::DeviceNotAvailable => {
                        tracing::error!("audio device lost: {err}; reopening on next song");
                        audio_dead.store(true, Ordering::SeqCst);
                    }
                    // e.g. xrun: cpal recovers internally (ALSA prepare()),
                    // the stream stays alive.
                    _ => {
                        tracing::warn!("audio stream error: {err}");
                    }
                }
            })
            .open_stream()
            .map_err(|e| e.to_string())
    }

    /// Recreates the output sink if the device died (or was never opened).
    /// Returns false if the sink could not be opened (device still missing).
    fn ensure_sink(&self) -> bool {
        let dead = self.audio_dead.load(Ordering::SeqCst);
        let has_device = self.device.lock().unwrap().is_some();
        if !dead && has_device {
            return true;
        }
        // Clear the stale death signal before opening: the old sink's worker
        // thread is gone, so only the new stream's callback can set the flag.
        self.audio_dead.store(false, Ordering::SeqCst);
        let sink = match Self::open_sink(self.audio_dead.clone()) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("failed to reopen audio sink: {e}");
                return false;
            }
        };
        *self.device.lock().unwrap() = Some(sink);
        // The old player (if any) is attached to the dead mixer: its source
        // chain is pumped by the stream's data callback, which stopped firing,
        // so `empty()` would never become true.
        *self.player.lock().unwrap() = None;
        true
    }

    /// Play `filepath`, blocking until done or stopped.
    pub fn play(&self, filepath: &Path) -> bool {
        if !filepath.exists() {
            return false;
        }
        self.stop_event.store(false, Ordering::SeqCst);

        // If the device died while idle (e.g. during a long !pause), recreate
        // the sink before starting the song.
        if !self.ensure_sink() {
            return false;
        }

        let file = match File::open(filepath) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let player = {
            let device_guard = self.device.lock().unwrap();
            let mixer = device_guard
                .as_ref()
                .expect("sink just opened")
                .mixer();
            rodio_play(mixer, BufReader::new(file))
        };
        let player = match player {
            Ok(p) => p,
            Err(_) => return false,
        };
        // Each song gets a fresh rodio `Player` (default volume 1.0); carry
        // the bot's volume level over so `!volume` survives song changes.
        player.set_volume(*self.current_volume.lock().unwrap());
        self.is_playing.store(true, Ordering::SeqCst);
        *self.player.lock().unwrap() = Some(player);

        loop {
            // The device can die mid-song (PipeWire restart): the stream's
            // worker thread exits, the source stops being pumped and
            // `empty()` never becomes true. Bail out so the queue advances
            // and the next `play` reopens the sink.
            if self.audio_dead.load(Ordering::SeqCst) {
                tracing::error!(
                    "audio device died during playback of '{}'",
                    filepath.display()
                );
                self.is_playing.store(false, Ordering::SeqCst);
                return false;
            }
            let done = self
                .player
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|p| p.empty());
            // Break as soon as the song is done, even if the pause flag is set:
            // a finished song has nothing left to pause, and waiting on
            // `done && !paused` would spin forever if the song ended at the
            // same instant it was paused (the flag is never cleared on its own).
            if done {
                break;
            }
            if self.stop_event.load(Ordering::SeqCst) {
                self.is_playing.store(false, Ordering::SeqCst);
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
        self.is_playing.store(false, Ordering::SeqCst);
        true
    }

    pub fn pause(&self) {
        if self.is_playing.load(Ordering::SeqCst) && !self.is_paused() {
            if let Some(p) = self.player.lock().unwrap().as_mut() {
                p.pause();
            }
        }
    }

    pub fn resume(&self) {
        if self.is_paused() {
            if let Some(p) = self.player.lock().unwrap().as_mut() {
                p.play();
            }
        }
    }

    pub fn stop(&self) {
        self.stop_event.store(true, Ordering::SeqCst);
        if let Some(p) = self.player.lock().unwrap().as_mut() {
            p.stop();
        }
        self.is_playing.store(false, Ordering::SeqCst);
    }

    pub fn is_playing(&self) -> bool {
        self.is_playing.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self) -> bool {
        self.player
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|p| p.is_paused())
    }

    pub fn set_volume(&self, level: f32) {
        let level = level.clamp(0.0, 1.0);
        *self.current_volume.lock().unwrap() = level;
        if let Some(p) = self.player.lock().unwrap().as_mut() {
            p.set_volume(level);
        }
    }
}