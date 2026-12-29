//! NDI itself: nstack, our own library, or the closed one. Each is a file on the box, and CI has neither,
//! so the tests make two that only write down what they are asked for.

use std::convert::Infallible;
use std::fs;
use std::mem::replace;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender as Ends};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use anyhow::{anyhow, Context};
use av_capture::capture::FrameRate;
use av_ndi::library::NdiLibrary;
use av_ndi::library_choice::{NdiLibraryChoice, CRASHES_WITHIN};
use av_ndi::ndi::{NdiFinder, NdiSendHandle, NdiSender, SentPicture, SentSound};
use av_ndi::start_mark::{End, Standing, StartMark};
use tracing::{info, warn};

use crate::{held, Network, Sender, SoundSender};

/// The real NDI, through one library for all outputs: each library gives out the ports by itself.
///
/// nstack is opened when this is made, and one that hangs then ends the process after ten seconds. One that
/// ended a process leaves the file `mark`, and the next process leaves it alone. A program that ends by
/// itself waits for [`Outputs::end`](crate::Outputs::end) and drops this, or the end is put down to nstack
/// when it is still on trial.
pub struct Ndi {
    used: Mutex<Used>,
    mark: &'static StartMark,
}

struct Used {
    choice: NdiLibraryChoice,
    /// `None` while there is none, and then the next output tries again.
    library: Option<NdiLibrary>,
    /// The closed one can still take the place of nstack: no output was in the network yet.
    may_change: bool,
    /// The trial of the start.
    _began: Option<Began>,
}

impl Ndi {
    /// `wanted`, and the closed library where nstack cannot be used. That file goes when the closed one is
    /// wanted.
    pub fn open(wanted: NdiLibrary, mark: PathBuf) -> Self {
        let mark = the_mark(End::Sender, mark);
        let choice = NdiLibraryChoice::under(Arc::clone(mark), wanted);
        if wanted == NdiLibrary::Sdk {
            choice.want(wanted);
        }
        let ndi = Self::with(choice, mark);
        let mut used = held(&ndi.used);
        if let Some(why) = used.choice.problem() {
            warn!("{why}");
        }
        used.may_change = used.library == Some(NdiLibrary::Nstack);
        drop(used);
        ndi
    }

    /// nstack, for a program that has nothing but its outputs. Nothing takes its place: while it cannot be
    /// used, the outputs are lost and say why. It is tried again with each of them, and one that ended the
    /// process before is, a minute after the start.
    pub fn only_nstack(mark: PathBuf) -> Self {
        let mark = the_mark(End::Outputs, mark);
        Self::with(NdiLibraryChoice::only_nstack(Arc::clone(mark)), mark)
    }

    fn with(choice: NdiLibraryChoice, mark: &'static StartMark) -> Self {
        // The log has the reason, and the first output is told it too.
        let (library, began) = start(&choice, mark).ok().unzip();
        Self {
            used: Mutex::new(Used {
                choice,
                library,
                may_change: false,
                _began: began.flatten(),
            }),
            mark,
        }
    }
}

/// The trial of a library that was opened. It has threads of its own from then on, and there may be no
/// output that is on. It is over when this is dropped.
struct Began {
    ends: Option<Ends<Infallible>>,
    thread: Option<JoinHandle<()>>,
}

impl Began {
    fn new(trial: Trial) -> Self {
        let (ends, end) = channel();
        let watches = move || {
            let _ = end.recv_timeout(CRASHES_WITHIN);
            drop(trial);
        };
        Self {
            ends: Some(ends),
            thread: Some(thread::spawn(watches)),
        }
    }
}

impl Drop for Began {
    fn drop(&mut self) {
        self.ends = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// There is one in a process, and it is needed until the end.
fn the_mark(end: End, file: PathBuf) -> &'static Arc<StartMark> {
    if let Some(folder) = file.parent() {
        // On a new box nothing was kept yet. Without a mark nstack is refused, and the log says why.
        let _ = fs::create_dir_all(folder);
    }
    Box::leak(Box::new(Arc::new(StartMark::new(end, file))))
}

/// Opens the library that is to be used now.
fn start(
    choice: &NdiLibraryChoice,
    mark: &'static StartMark,
) -> Result<(NdiLibrary, Option<Began>), String> {
    let mut trial = None;
    let library = choice.open(|library| match library {
        // It is opened with the first output, as ever.
        NdiLibrary::Sdk => Ok(library),
        ours => {
            // Before the one of `choice` is over: nothing may be between the two.
            trial = Ours(mark).on_trial();
            NdiFinder::with_library(ours).map(|_| library)
        }
    })?;
    info!("NDI goes out through {}", library.name());
    let trial = trial.filter(|_| library == NdiLibrary::Nstack);
    Ok((library, trial.map(Began::new)))
}

impl Network for Ndi {
    fn sender(&self, name: &str, rate: NonZeroU32) -> anyhow::Result<Box<dyn Sender>> {
        let rate = FrameRate {
            numerator: rate.get(),
            denominator: 1,
        };
        // The outputs come one after another anyway.
        let mut used = held(&self.used);
        let library = match used.library {
            Some(library) => library,
            None => {
                let started = start(&used.choice, self.mark);
                let (library, began) = started.map_err(|why| anyhow!(why))?;
                (used.library, used._began) = (Some(library), began);
                library
            }
        };
        let mut ours = (library == NdiLibrary::Nstack).then_some(Ours(self.mark));
        // Receivers that know the port come at once.
        let mut trial = ours.and_then(Ours::on_trial);
        let sender = match NdiSender::with_library(library, name, rate) {
            Err(why) if used.may_change => {
                let sender = NdiSender::with_library(NdiLibrary::Sdk, name, rate)
                    .with_context(|| format!("nor does nstack make an output: {why:#}"))?;
                warn!("nstack makes no output, and the closed library takes its place: {why:#}");
                used.library = Some(NdiLibrary::Sdk);
                (ours, trial) = (None, None);
                sender
            }
            made => made?,
        };
        used.may_change = false;
        let handle = sender.handle();
        Ok(Box::new(Output {
            sender,
            handle,
            ours,
            trial,
            has_shown: false,
            has_spoken: false,
        }))
    }
}

/// What ends the process while nstack does something for the first time is put down to it, and the next
/// process leaves it alone. Else it would end everything else in there again and again, a second after each
/// start.
#[derive(Clone, Copy)]
struct Ours(&'static StartMark);

struct Trial {
    /// It stays on the disk when what is tried does not come back. Then the log says so after 20 seconds.
    _mark: Standing<'static>,
    since: Instant,
}

impl Ours {
    /// From now on. Not longer than it has to be: a power failure would be put down to nstack too.
    fn on_trial(self) -> Option<Trial> {
        let mark = self.0.put(NdiLibrary::Nstack.name(), false);
        let mark =
            mark.inspect_err(|why| warn!("nstack would be used again if it ended this now: {why}"));
        Some(Trial {
            _mark: mark.ok()?,
            since: Instant::now(),
        })
    }
}

impl Trial {
    fn is_over(&mut self) -> bool {
        self.since.elapsed() >= CRASHES_WITHIN
    }
}

struct Output {
    sender: NdiSender,
    handle: NdiSendHandle,
    /// When it is nstack that sends.
    ours: Option<Ours>,
    /// Of its start or of its first picture.
    trial: Option<Trial>,
    has_shown: bool,
    has_spoken: bool,
}

impl Sender for Output {
    fn follow_network(&mut self) -> anyhow::Result<()> {
        self.trial.take_if(Trial::is_over);
        if self.sender.maybe_reannounce()? {
            // It is another one now, and its receivers come back.
            self.trial = self.ours.and_then(Ours::on_trial);
            (self.has_shown, self.has_spoken) = (false, false);
        }
        Ok(())
    }

    fn receivers(&self) -> u32 {
        self.handle.receivers()
    }

    fn port(&self) -> Option<u16> {
        self.sender.port()
    }

    fn picture(&mut self, picture: &SentPicture) -> anyhow::Result<()> {
        if !replace(&mut self.has_shown, true) {
            self.trial = self.ours.and_then(Ours::on_trial);
        }
        self.sender.send_picture(picture)
    }

    fn voice(&mut self) -> Box<dyn SoundSender> {
        let is_first = !replace(&mut self.has_spoken, true);
        let ours = self.ours.filter(|_| is_first);
        Box::new(Voice {
            handle: self.sender.handle(),
            trial: ours.and_then(Ours::on_trial),
        })
    }
}

struct Voice {
    handle: NdiSendHandle,
    trial: Option<Trial>,
}

impl SoundSender for Voice {
    fn sound(&mut self, sound: &SentSound) -> anyhow::Result<()> {
        // While it announces itself anew there is nobody to hear it.
        self.handle.send_sound(sound)?;
        self.trial.take_if(Trial::is_over);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program may end right after that.
    #[test]
    fn the_trial_of_the_start_is_over_when_it_is_dropped() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("mark");
        let mark = the_mark(End::Sender, file.clone());
        for _ in 0..20 {
            let began = Began::new(Ours(mark).on_trial().unwrap());
            assert!(file.exists());
            drop(began);
            assert!(!file.exists());
        }
    }
}
