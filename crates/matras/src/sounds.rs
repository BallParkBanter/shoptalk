//! Call sounds: the same ring the gomon web client plays.
//!
//! vertushka synthesises them with WebAudio
//! (`comms/apps/meeting-web/src/call/sounds.ts`); these are those notes
//! rendered to WAV, one period each, so looping one is the same ring.
//!
//! Played from a file in the cache rather than from memory: a GtkMediaFile
//! over GStreamer is reliable with a path and nothing else.

use std::path::PathBuf;

use gtk::prelude::*;

/// Incoming call: E5-G5-B5-E6 every 2.6 s.
pub const RINGTONE: Sound = Sound("ringtone.wav", include_bytes!("../sounds/ringtone.wav"));
/// Waiting for the other side to answer: two soft tones every 3.2 s.
pub const RINGBACK: Sound = Sound("ringback.wav", include_bytes!("../sounds/ringback.wav"));

pub struct Sound(&'static str, &'static [u8]);

/// A sound looping until dropped.
pub struct Looping(gtk::MediaFile);

impl Drop for Looping {
    fn drop(&mut self) {
        self.0.set_playing(false);
    }
}

impl Sound {
    pub fn play_looping(&self) -> Option<Looping> {
        let media = gtk::MediaFile::for_filename(self.file()?);
        media.set_loop(true);
        media.play();
        Some(Looping(media))
    }

    fn file(&self) -> Option<PathBuf> {
        let path = gtk::glib::user_cache_dir()
            .join(crate::APP_ID)
            .join("sounds")
            .join(self.0);
        if std::fs::read(&path).ok().as_deref() != Some(self.1) {
            let written = std::fs::create_dir_all(path.parent()?)
                .and_then(|()| std::fs::write(&path, self.1));
            if let Err(error) = written {
                tracing::warn!(%error, "could not write the call sound");
                return None;
            }
        }
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_rings_open_and_loop() {
        crate::gtk_test::run(|| {
            for sound in [RINGTONE, RINGBACK] {
                let ring = sound.play_looping().expect("the sound file is written");
                let media = &ring.0;
                let ctx = gtk::glib::MainContext::default();
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !media.is_prepared()
                    && media.error().is_none()
                    && std::time::Instant::now() < until
                {
                    ctx.iteration(false);
                }
                assert!(media.error().is_none(), "{}: {:?}", sound.0, media.error());
                assert!(media.is_prepared(), "{} never got ready", sound.0);
                assert!(media.is_loop() && media.is_playing());
                drop(ring);
            }
        });
    }
}
