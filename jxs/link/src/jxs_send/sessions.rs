//! Issue 1387 / vstack#97: the sender's encoder sessions (`handoff.rs`'s feeder owns them) and
//! `jxs-open`, the thread that opens and closes them. Built only with the `jxs` feature.
//!
//! The library cannot change the bpp of a live session, so a bpp step is a new session that
//! takes over at a frame boundary. Opening one creates the library's threads and maps their
//! memory, closing it joins and unmaps them. An open took mostly 50-120 ms on the loaded PP
//! cameras (19.12.2026, four 8 MiB stacks in locked memory; they are 1 MiB now), and steps there
//! cost frames. So neither runs on a thread a frame waits for: `jxs-feed` asks for a session and
//! goes on with the running one until the answer is there, and both threads give the halves of a
//! finished session back.

use super::handoff::{pin, raise_fifo, Job};
use super::{slice_threads_for, SenderOptions};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::time::Instant;
use svt_jpegxs_sys::{
    open_pipelined, ChromaFormat, EncoderInput, EncoderOutput, EncoderSettings, JxsError,
};

/// A frame geometry: width, height, chroma sampling.
pub(super) type Geometry = (u32, u32, ChromaFormat);

/// The geometry a session takes.
fn geometry_of(i: &EncoderInput) -> Geometry {
    (i.width(), i.height(), i.chroma())
}

/// The packet thread's half of a session. The library closes when it drops: the feeder's half
/// is always given back first.
pub(super) struct Output {
    half: EncoderOutput,
    /// Test only: what the close takes longer, on whichever thread it runs.
    #[cfg(test)]
    stall: std::time::Duration,
}

impl std::ops::Deref for Output {
    type Target = EncoderOutput;

    fn deref(&self) -> &EncoderOutput {
        &self.half
    }
}

#[cfg(test)]
impl Drop for Output {
    fn drop(&mut self) {
        std::thread::sleep(self.stall);
    }
}

/// Open a session for `g` at `bpp` (logged either way); the caller announces it.
fn open_session(
    g: Geometry,
    bpp: u32,
    cores: &[usize],
    _opts: &SenderOptions,
) -> Result<(EncoderInput, Output), JxsError> {
    let (w, h, chroma) = g;
    let threads = slice_threads_for(cores);
    let mut settings = EncoderSettings::issue_1387(w, h)
        .with_slice_threads(threads)
        .with_chroma(chroma);
    settings.bpp_numerator = bpp;
    let started = Instant::now();
    match open_pipelined(settings) {
        Ok((i, o)) => {
            tracing::info!(
                "jxs send: encoder open {w}x{h} {}, {bpp} bpp, {} bytes per frame, {threads} slice threads on cores {cores:?}, opened in {:.2} ms (issue 1387)",
                chroma.label(),
                i.bytes_per_frame(),
                started.elapsed().as_secs_f64() * 1e3
            );
            let o = Output {
                half: o,
                #[cfg(test)]
                stall: _opts.session_stall,
            };
            Ok((i, o))
        }
        Err(e) => {
            tracing::error!(
                "jxs send: {e} -- {w}x{h} {} at {bpp} bpp is not sent (issue 1387)",
                chroma.label()
            );
            Err(e)
        }
    }
}

/// What `jxs-open` is asked to do.
pub(super) enum Ask {
    /// Open a session; the answer is an [`Opened`].
    Open { geometry: Geometry, bpp: u32 },
    /// The feeder's half of a session it is done with. It always comes before the other half of
    /// the same session, so the library closes on [`Ask::CloseOutput`].
    CloseInput(EncoderInput),
    /// The packet thread's half: every frame of the session is sent.
    CloseOutput(Output),
}

/// `jxs-open`'s answer to [`Ask::Open`].
pub(super) struct Opened {
    geometry: Geometry,
    bpp: u32,
    session: Result<(EncoderInput, Output), JxsError>,
}

/// `jxs-open`: the session opens and closes of one link, one after the other, until the feeder
/// and the packet thread are both gone. The library's threads inherit this thread's cores (and
/// its SCHED_FIFO when the link runs at one), like those of the feeder's own first open.
pub(super) fn run_opener(
    asks: Receiver<Ask>,
    opened: Sender<Opened>,
    cores: Vec<usize>,
    opts: SenderOptions,
) {
    pin("jxs-open", &cores);
    raise_fifo("jxs-open and the encoder threads", opts.fifo, true);
    for ask in asks {
        match ask {
            Ask::Open { geometry, bpp } => {
                #[cfg(test)]
                std::thread::sleep(opts.session_stall);
                let session = open_session(geometry, bpp, &cores, &opts);
                // a feeder already gone: the session closes here
                let _ = opened.send(Opened {
                    geometry,
                    bpp,
                    session,
                });
            }
            Ask::CloseInput(input) => drop(input),
            Ask::CloseOutput(output) => {
                let started = Instant::now();
                drop(output);
                tracing::info!(
                    "jxs send: the previous encoder closed in {:.2} ms (vstack#97)",
                    started.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// Give a half of a finished session to `jxs-open`. With that thread gone it closes right here
/// (the send hands it back and it drops).
pub(super) fn retire(asks: &Sender<Ask>, half: Ask) {
    let _ = asks.send(half);
}

/// The feeder's encoder sessions: the one frames go to, and one prepared at another bpp that
/// takes over at the next frame boundary (issue 1387 auto bpp). No frame waits on a bpp change
/// and none is lost.
pub(super) struct Sessions {
    cores: Vec<usize>,
    opts: SenderOptions,
    asks: Sender<Ask>,
    opened: Receiver<Opened>,
    input: Option<EncoderInput>,
    /// The bpp `input` was opened at.
    bpp: u32,
    /// `jxs-open` works on a session: one at a time.
    asked: bool,
    next: Option<(EncoderInput, Output, u32)>,
    /// A bpp whose session was refused: not retried until the wanted bpp changes.
    refused_bpp: Option<u32>,
    /// A geometry + bpp the encoder refused: never re-opened (and re-logged) per frame; another
    /// bpp (an auto step) tries that geometry again.
    refused_geometry: Option<(Geometry, u32)>,
}

impl Sessions {
    pub(super) fn new(
        cores: Vec<usize>,
        opts: SenderOptions,
        asks: Sender<Ask>,
        opened: Receiver<Opened>,
    ) -> Self {
        Self {
            cores,
            opts,
            asks,
            opened,
            input: None,
            bpp: opts.bpp.start(),
            asked: false,
            next: None,
            refused_bpp: None,
            refused_geometry: None,
        }
    }

    pub(super) fn cores(&self) -> &[usize] {
        &self.cores
    }

    /// The running session's submitting half.
    pub(super) fn input(&self) -> Option<&EncoderInput> {
        self.input.as_ref()
    }

    /// Put `input` in the running session's place and give the old one's half back, before the
    /// packet thread learns of the change and gives back the other (see [`Ask::CloseInput`]).
    pub(super) fn replace_input(&mut self, input: Option<EncoderInput>) {
        if let Some(old) = std::mem::replace(&mut self.input, input) {
            retire(&self.asks, Ask::CloseInput(old));
        }
    }

    /// A prepared session nobody will use.
    fn discard(&self, input: EncoderInput, output: Output) {
        retire(&self.asks, Ask::CloseInput(input));
        retire(&self.asks, Ask::CloseOutput(output));
    }

    /// Make `input` a session for `g`, announcing it to the packet thread: the prepared one when
    /// it fits, else a new one at `want`, opened right here (there is no session a frame could
    /// go to meanwhile). `Ok(false)` = refused (logged), `Err(())` = the packet thread is gone.
    pub(super) fn ensure(
        &mut self,
        g: Geometry,
        want: u32,
        job_tx: &SyncSender<Job>,
    ) -> Result<bool, ()> {
        if let Some((ni, no, nb)) = self.next.take() {
            if geometry_of(&ni) == g {
                // the frame boundary: frames from here on go to the new session
                self.replace_input(Some(ni));
                self.bpp = nb;
                job_tx
                    .send(Job::Session {
                        output: no,
                        bpp: nb,
                    })
                    .map_err(|_| ())?;
            } else {
                self.discard(ni, no);
            }
        }
        if self.input.as_ref().is_some_and(|i| geometry_of(i) == g) {
            return Ok(true);
        }
        self.replace_input(None);
        if self.refused_geometry == Some((g, want)) {
            return Ok(false);
        }
        match open_session(g, want, &self.cores, &self.opts) {
            Ok((i, o)) => {
                job_tx
                    .send(Job::Session {
                        output: o,
                        bpp: want,
                    })
                    .map_err(|_| ())?;
                self.input = Some(i);
                self.bpp = want;
                // the geometry is sent again: a later refusal at the old bpp is told anew
                self.refused_geometry = None;
                Ok(true)
            }
            Err(_) => {
                self.refused_geometry = Some((g, want));
                // a step the controller waits on is not coming (else it holds Pending for good)
                job_tx
                    .send(Job::Refused {
                        bpp: want,
                        penalize: false,
                    })
                    .map_err(|_| ())?;
                Ok(false)
            }
        }
    }

    /// Between frames: take what `jxs-open` finished, and when the wanted bpp differs from the
    /// running one, ask it for a session at that bpp (once). `Err(())` = the packet thread is
    /// gone.
    pub(super) fn prepare(&mut self, want: u32, job_tx: &SyncSender<Job>) -> Result<(), ()> {
        if self.refused_bpp.is_some_and(|b| b != want) {
            self.refused_bpp = None;
        }
        if self.next.as_ref().is_some_and(|n| n.2 != want) {
            // the controller changed its mind before the swap
            if let Some((i, o, _)) = self.next.take() {
                self.discard(i, o);
            }
        }
        let running = self.input.as_ref().map(geometry_of);
        match self.opened.try_recv() {
            Ok(o) => {
                self.asked = false;
                // a session of that bpp may run already: opened by the feeder after a codec error
                let wanted = o.bpp == want && o.bpp != self.bpp && Some(o.geometry) == running;
                match o.session {
                    // the bpp or the geometry changed while it opened
                    Ok((i, out)) if !wanted => self.discard(i, out),
                    Err(_) if !wanted => {}
                    session => self.prepared(session, want, job_tx)?,
                }
            }
            Err(TryRecvError::Empty) => {}
            // `jxs-open` is gone: no answer comes any more
            Err(TryRecvError::Disconnected) => self.asked = false,
        }
        let Some(geometry) = running else {
            return Ok(());
        };
        if want == self.bpp || self.asked || self.next.is_some() || self.refused_bpp == Some(want) {
            return Ok(());
        }
        self.asked = self
            .asks
            .send(Ask::Open {
                geometry,
                bpp: want,
            })
            .is_ok();
        if self.asked {
            return Ok(());
        }
        // it panicked: a step that costs a frame beats a bpp frozen for good
        tracing::error!("jxs send: the jxs-open thread is gone -- opening here (vstack#97)");
        let session = open_session(geometry, want, &self.cores, &self.opts);
        self.prepared(session, want, job_tx)
    }

    /// The session wanted at `want` is open (it takes over at the next frame) or refused.
    fn prepared(
        &mut self,
        session: Result<(EncoderInput, Output), JxsError>,
        want: u32,
        job_tx: &SyncSender<Job>,
    ) -> Result<(), ()> {
        match session {
            Ok((i, o)) => self.next = Some((i, o, want)),
            Err(_) => {
                self.refused_bpp = Some(want);
                job_tx
                    .send(Job::Refused {
                        bpp: want,
                        penalize: true,
                    })
                    .map_err(|_| ())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const G: Geometry = (64, 32, ChromaFormat::Yuv422);

    /// The feeder's sessions with the test in the place of `jxs-open` and of the packet thread.
    struct Rig {
        s: Sessions,
        asks: Receiver<Ask>,
        opened: Sender<Opened>,
        job_tx: SyncSender<Job>,
        jobs: Receiver<Job>,
    }

    fn options() -> SenderOptions {
        SenderOptions::new(super::super::BppMode::Fixed(4), None)
    }

    fn rig() -> Rig {
        let (ask_tx, asks) = mpsc::channel();
        let (opened, opened_rx) = mpsc::channel();
        let (job_tx, jobs) = mpsc::sync_channel(8);
        Rig {
            s: Sessions::new(vec![0], options(), ask_tx, opened_rx),
            asks,
            opened,
            job_tx,
            jobs,
        }
    }

    impl Rig {
        fn ensure(&mut self, g: Geometry, want: u32) -> Result<bool, ()> {
            self.s.ensure(g, want, &self.job_tx)
        }

        fn prepare(&mut self, want: u32) {
            assert_eq!(self.s.prepare(want, &self.job_tx), Ok(()));
        }

        /// The one open asked for; nothing else was asked.
        fn asked(&self) -> (Geometry, u32) {
            let Ok(Ask::Open { geometry, bpp }) = self.asks.try_recv() else {
                panic!("no open was asked for");
            };
            self.idle();
            (geometry, bpp)
        }

        fn idle(&self) {
            assert!(self.asks.try_recv().is_err(), "nothing more to do");
        }

        fn answer(&self, (geometry, bpp): (Geometry, u32)) {
            let session = open_session(geometry, bpp, &[0], &options());
            let _ = self.opened.send(Opened {
                geometry,
                bpp,
                session,
            });
        }

        /// A whole session came back: the feeder's half first, so the library closes on the
        /// other one.
        fn closes_a_session_of(&self, bytes: usize) {
            let Ok(Ask::CloseInput(i)) = self.asks.try_recv() else {
                panic!("the input half comes first");
            };
            assert_eq!(i.bytes_per_frame(), bytes);
            assert!(matches!(self.asks.try_recv(), Ok(Ask::CloseOutput(_))));
        }

        fn session_job(&self) -> Option<u32> {
            match self.jobs.try_recv() {
                Ok(Job::Session { bpp, .. }) => Some(bpp),
                _ => None,
            }
        }
    }

    fn bytes(bpp: u32) -> usize {
        (G.0 * G.1 * bpp / 8) as usize
    }

    /// vstack#97: the running session takes every frame while the next one opens; that is asked
    /// for once, takes over at the next frame, and the old one is given back, not closed here.
    #[test]
    fn a_step_keeps_the_running_session_until_the_next_one_is_open() {
        let mut r = rig();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.prepare(4);
        r.idle();
        r.prepare(5);
        let ask = r.asked();
        assert_eq!(ask, (G, 5));
        for _ in 0..3 {
            assert_eq!(r.ensure(G, 5), Ok(true));
            r.prepare(5);
            assert_eq!(r.s.input().unwrap().bytes_per_frame(), bytes(4));
        }
        assert_eq!(r.session_job(), None, "no swap before it is open");
        r.idle();
        r.answer(ask);
        r.prepare(5);
        assert_eq!(r.ensure(G, 5), Ok(true));
        assert_eq!(r.session_job(), Some(5));
        assert_eq!(r.s.input().unwrap().bytes_per_frame(), bytes(5));
        assert!(
            matches!(r.asks.try_recv(), Ok(Ask::CloseInput(i)) if i.bytes_per_frame() == bytes(4))
        );
        r.prepare(5);
        r.idle();
        // the way back is asked for again
        r.prepare(4);
        assert_eq!(r.asked(), (G, 4));
    }

    /// The wanted bpp changed while a session opened: that one is given back whole, and the bpp
    /// wanted now is asked for.
    #[test]
    fn a_session_nobody_wants_any_more_is_given_back() {
        let mut r = rig();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.prepare(5);
        let five = r.asked();
        // one open at a time: the new wish waits for the answer
        r.prepare(6);
        r.idle();
        r.answer(five);
        r.prepare(6);
        r.closes_a_session_of(bytes(5));
        let six = r.asked();
        assert_eq!(six, (G, 6));
        // prepared, then unwanted before the frame that would have swapped it in
        r.answer(six);
        r.prepare(6);
        r.idle();
        r.prepare(4);
        r.closes_a_session_of(bytes(6));
        r.idle();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), None);
        assert_eq!(r.s.input().unwrap().bytes_per_frame(), bytes(4));
    }

    /// The refusal of a bpp the controller left meanwhile is dropped: told as one of the new bpp
    /// it would keep the link from ever trying that.
    #[test]
    fn a_refusal_of_a_bpp_nobody_wants_any_more_is_dropped() {
        let mut r = rig();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.prepare(0);
        let zero = r.asked();
        r.answer(zero);
        r.prepare(5);
        assert!(r.jobs.try_recv().is_err(), "no refusal of 5 bpp");
        assert_eq!(r.asked(), (G, 5));
    }

    /// The picture size changed while a session for the old one opened or waited.
    #[test]
    fn a_session_of_another_geometry_never_takes_a_frame() {
        let big: Geometry = (64, 64, ChromaFormat::Yuv422);
        let mut r = rig();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.prepare(5);
        let ask = r.asked();
        assert_eq!(r.ensure(big, 5), Ok(true));
        assert_eq!(r.session_job(), Some(5), "opened at once: no session fits");
        assert!(matches!(r.asks.try_recv(), Ok(Ask::CloseInput(_))));
        r.answer(ask);
        r.prepare(5);
        r.closes_a_session_of(bytes(5));
        r.idle();
        // and one that was already prepared
        r.prepare(6);
        r.answer(r.asked());
        r.prepare(6);
        assert_eq!(r.ensure(G, 6), Ok(true));
        r.closes_a_session_of(bytes(6) * 2);
        assert!(matches!(r.asks.try_recv(), Ok(Ask::CloseInput(_))));
        r.idle();
        assert_eq!(r.session_job(), Some(6));
        assert_eq!(r.s.input().unwrap().height(), 32);
    }

    /// The running session failed while the next one opened, and the feeder opened one at the
    /// wanted bpp itself: the late answer is a second one of the same bpp.
    #[test]
    fn a_late_answer_at_the_bpp_already_running_is_given_back() {
        let mut r = rig();
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.prepare(5);
        let ask = r.asked();
        r.s.replace_input(None);
        assert!(matches!(r.asks.try_recv(), Ok(Ask::CloseInput(_))));
        assert_eq!(r.ensure(G, 5), Ok(true));
        assert_eq!(r.session_job(), Some(5));
        r.answer(ask);
        r.prepare(5);
        r.closes_a_session_of(bytes(5));
        assert_eq!(r.ensure(G, 5), Ok(true));
        assert_eq!(r.session_job(), None);
        r.idle();
    }

    /// `jxs-open` is gone (it panicked), before a step or while it worked on one: the feeder
    /// opens and closes the sessions itself, so the bpp never freezes.
    #[test]
    fn a_step_goes_on_without_the_opener() {
        for asked_before in [false, true] {
            let mut r = rig();
            assert_eq!(r.ensure(G, 4), Ok(true));
            assert_eq!(r.session_job(), Some(4));
            if asked_before {
                r.prepare(5);
            }
            let Rig {
                mut s,
                asks,
                opened,
                job_tx,
                jobs,
            } = r;
            drop((asks, opened));
            assert_eq!(s.prepare(5, &job_tx), Ok(()));
            assert_eq!(s.ensure(G, 5, &job_tx), Ok(true));
            assert!(matches!(jobs.try_recv(), Ok(Job::Session { bpp: 5, .. })));
            assert_eq!(s.input().unwrap().bytes_per_frame(), bytes(5));
            // a refused level is still told
            assert_eq!(s.prepare(0, &job_tx), Ok(()));
            assert!(matches!(
                jobs.try_recv(),
                Ok(Job::Refused {
                    bpp: 0,
                    penalize: true
                })
            ));
        }
    }

    /// A geometry refused once at a bpp, then sent at another: when a controller later steps to
    /// that bpp and the running session dies meanwhile, the refusal is told again, or the
    /// controller waits for good while no frame is sent.
    #[test]
    fn a_refusal_is_told_again_after_the_geometry_was_sent_at_another_bpp() {
        let mut r = rig();
        let refused = |r: &Rig| matches!(r.jobs.try_recv(), Ok(Job::Refused { bpp: 0, .. }));
        assert_eq!(r.ensure(G, 0), Ok(false));
        assert!(refused(&r));
        assert_eq!(r.ensure(G, 4), Ok(true));
        assert_eq!(r.session_job(), Some(4));
        r.s.replace_input(None);
        assert_eq!(r.ensure(G, 0), Ok(false));
        assert!(refused(&r), "told again");
        assert_eq!(r.ensure(G, 0), Ok(false));
        assert!(!refused(&r), "once");
    }

    /// `jxs-open` opens what it is asked, closes what it gets, and ends with its askers.
    #[test]
    fn the_opener_answers_every_open_and_ends_with_its_askers() {
        let (ask_tx, asks) = mpsc::channel();
        let (opened_tx, opened) = mpsc::channel();
        let t = std::thread::spawn(move || {
            run_opener(asks, opened_tx, vec![0], options());
            crate::affinity::current_thread_cores()
        });
        let ask = |geometry, bpp| ask_tx.send(Ask::Open { geometry, bpp }).unwrap();
        ask(G, 5);
        ask(G, 0);
        let o = opened.recv().expect("an answer");
        assert_eq!((o.geometry, o.bpp), (G, 5));
        let (i, out) = o.session.expect("open");
        assert_eq!(i.bytes_per_frame(), bytes(5));
        let o = opened.recv().expect("an answer");
        assert_eq!(o.bpp, 0);
        assert!(o.session.is_err(), "0 bpp is refused");
        retire(&ask_tx, Ask::CloseInput(i));
        retire(&ask_tx, Ask::CloseOutput(out));
        drop(ask_tx);
        // the library's threads inherit the opener's cores: the link's own
        assert_eq!(t.join().expect("it ends"), Some(vec![0]));
    }

    /// A frame geometry the encoder refuses tells the packet thread (else a controller waiting on
    /// a step at that moment holds Pending for good), without blaming the bpp; a refused bpp
    /// does blame it (review round 1).
    #[test]
    fn a_refused_geometry_or_bpp_tells_the_packet_thread() {
        let mut r = rig();
        // an odd width: refused before the library sees it
        let g = |w, h| (w, h, ChromaFormat::Yuv422);
        assert_eq!(r.ensure(g(255, 64), 5), Ok(false));
        assert!(matches!(
            r.jobs.try_recv(),
            Ok(Job::Refused {
                bpp: 5,
                penalize: false
            })
        ));
        // the same geometry again is not re-opened, not re-announced
        assert_eq!(r.ensure(g(255, 64), 5), Ok(false));
        assert!(r.jobs.try_recv().is_err());
        // a geometry refused at ONE bpp (0) opens at another (4): never blocked for good
        assert_eq!(r.ensure(g(64, 32), 0), Ok(false));
        assert!(matches!(r.jobs.try_recv(), Ok(Job::Refused { bpp: 0, .. })));
        assert_eq!(r.ensure(g(64, 32), 4), Ok(true));
        assert!(matches!(r.jobs.try_recv(), Ok(Job::Session { bpp: 4, .. })));
        // the same size in another chroma sampling is another session (issue 1387 slice 3)
        assert_eq!(r.ensure((64, 32, ChromaFormat::Yuv420), 4), Ok(true));
        assert!(matches!(r.jobs.try_recv(), Ok(Job::Session { bpp: 4, .. })));
        // a bpp the library refuses for a good geometry (0 bpp): a refusal of that level
        assert_eq!(r.ensure(g(64, 16), 4), Ok(true));
        assert!(matches!(r.jobs.try_recv(), Ok(Job::Session { bpp: 4, .. })));
        // a session given up for each change of geometry
        while r.asks.try_recv().is_ok() {}
        r.prepare(0);
        r.answer(r.asked());
        r.prepare(0);
        assert!(matches!(
            r.jobs.try_recv(),
            Ok(Job::Refused {
                bpp: 0,
                penalize: true
            })
        ));
        assert!(r.s.next.is_none());
        // refused: not asked for again until another bpp is wanted
        r.prepare(0);
        r.idle();
        r.prepare(5);
        assert_eq!(r.asked().1, 5);
        r.answer((g(64, 16), 5));
        r.prepare(0);
        r.closes_a_session_of(64 * 16 * 5 / 8);
        assert_eq!(r.asked().1, 0, "and then it is");
    }
}
