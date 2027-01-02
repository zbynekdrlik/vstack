//! The file of a recording (vstack#196): Matroska with H.264 or H.265 and AAC or PCM, and the thread
//! that writes it. It comes from vswitcher's `vs-media`; vswitcher and streamer use it.
//!
//! A file that was cut, for example by a power failure, opens as it is and plays up to the cut, which
//! is one or two seconds before the failure.
//!
//! ```no_run
//! use std::sync::Arc;
//! use recording_file::{pcm, Codec, Film, Folder, Head, Later, Sound};
//! # fn encoded() -> Vec<u8> { Vec::new() }
//! # let start_ns = 0;
//!
//! let first = encoded();
//! let head = Head {
//!     codec: Codec::H264,
//!     width: 1920,
//!     height: 1080,
//!     rate: 30.try_into()?,
//!     sound: Sound::Pcm,
//!     start_ns,
//!     time_code: None,
//! };
//! let folder = Folder::new("/srv/_REC");
//! let (file, name) = folder.begin(start_ns, ".mkv")?;
//! let (later, writing) = Later::new(file, Arc::default())?;
//! let mut film = Film::begin(later, &head, &first)?;
//! film.picture(0, true, &first)?;
//! film.sound(0, pcm(&[[0.0; 2]; 1600]))?;
//! // First the index, then the wait until the disk has everything.
//! film.end()?;
//! writing.end()?;
//! println!("{name} is complete");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! When the disk fails, the next picture or sound that is put in says so, and [`Writing::end`] says it
//! again. While it only stands, [`Busy`] tells for how long; the film goes on for some seconds, see
//! [`Later`].
//!
//! The application decides when a file begins and ends, how its name ends, and what happens after an
//! error. It also keeps the sound that comes before its first picture does.
//!
//! Nothing is deleted unless the application starts a [`Cleaner`], which makes room for new recordings
//! by deleting the oldest (vstack#252).

#![cfg(target_os = "linux")]

mod alone;
mod disk;
mod error;
mod film;
mod folder;
mod h264;
mod h265;
mod old;
mod units;

pub use disk::{Begun, Busy, Later, Target, Writing};
pub use error::Error;
pub use film::{pcm, Codec, Film, Head, Sound, SAMPLES};
pub use folder::{Folder, Room, MORE, NAMED};
pub use old::{Cleaner, Deleted, Kind, Told};
