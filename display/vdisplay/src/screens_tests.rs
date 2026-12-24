use super::*;
use crate::config::{Health, VideoBandwidth, VideoLibrary};
use std::time::Duration;

/// Counts the threads a reconcile would start: none run.
#[derive(Default)]
struct Count {
    screens: Mutex<Vec<String>>,
    feeds: Mutex<Vec<Feed>>,
}

impl Launch for Count {
    fn screen(&self, s: &Arc<Screen>) {
        self.screens.lock().unwrap().push(s.key.clone());
    }
    fn feed(&self, f: &Arc<Feeder>) {
        self.feeds.lock().unwrap().push(f.feed.clone());
    }
}

/// No library starts here.
fn libraries() -> Libraries {
    Libraries::new("/no/such/folder".into())
}

fn screen(source: Option<&str>, bandwidth: VideoBandwidth) -> ScreenConfig {
    let mut c = ScreenConfig::default();
    c.video.ndi_source = source.map(str::to_string);
    c.video.bandwidth = bandwidth;
    c
}

fn config(screens: &[(&str, ScreenConfig)]) -> Config {
    Config {
        screens: screens
            .iter()
            .map(|(k, c)| (k.to_string(), c.clone()))
            .collect(),
        ..Config::default()
    }
}

fn feed(source: Option<&str>, bandwidth: VideoBandwidth) -> Feed {
    Feed {
        source: source.map(str::to_string),
        bandwidth,
        library: VideoLibrary::Sdk,
    }
}

const PGM: Option<&str> = Some("STRIH-SNV (program)");
const IK: Option<&str> = Some("STRIH-SNV (interkom)");

#[test]
fn screens_on_one_source_and_stream_share_one_receiver() {
    use VideoBandwidth::*;
    let mut off = screen(IK, Full);
    off.enabled = false;
    let cfg = config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(PGM, Full)),
        ("HDMI-A-3", screen(PGM, Preview)),
        ("DP-1", screen(None, Full)),
        ("DP-2", off),
    ]);
    let f = feeds(&cfg);
    assert_eq!(f.len(), 3, "{f:?}");
    assert_eq!(f[&feed(PGM, Full)], ["HDMI-A-1", "HDMI-A-2"]);
    assert_eq!(f[&feed(PGM, Preview)], ["HDMI-A-3"]);
    assert_eq!(f[&feed(None, Full)], ["DP-1"]);
    assert!(
        !f.contains_key(&feed(IK, Full)),
        "a disabled screen takes nothing"
    );
    assert_eq!(feed(PGM, Preview).video().ndi_source.as_deref(), PGM);
    assert_eq!(feed(PGM, Preview).video().bandwidth, Preview);

    // vstack#154: each library has a receiver of its own
    let mut ours = screen(PGM, Full);
    ours.video.library = VideoLibrary::Nstack;
    let f = feeds(&config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", ours.clone()),
    ]));
    assert_eq!(f.len(), 2, "{f:?}");
    assert_eq!(f[&Feed::of(&ours)], ["HDMI-A-2"]);
    assert_eq!(Feed::of(&ours).video().library, VideoLibrary::Nstack);
}

#[test]
fn the_plan_starts_stops_and_updates_by_key() {
    use VideoBandwidth::*;
    let running: BTreeMap<String, ScreenConfig> = [
        ("HDMI-A-1".to_string(), screen(PGM, Full)),
        ("HDMI-A-2".to_string(), screen(PGM, Full)),
        ("HDMI-A-3".to_string(), screen(PGM, Full)),
    ]
    .into();
    let mut off = screen(PGM, Full);
    off.enabled = false;
    let want = config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(IK, Full)),
        ("HDMI-A-3", off),
        ("DP-1", screen(PGM, Full)),
    ]);
    assert_eq!(
        plan(&running, &want),
        Plan {
            start: vec!["DP-1".into()],
            stop: vec!["HDMI-A-3".into()],
            update: vec!["HDMI-A-2".into()],
        }
    );
    assert_eq!(plan(&running, &config(&[])).stop.len(), 3);
    assert_eq!(plan(&BTreeMap::new(), &Config::default()).start, ["auto"]);
    assert_eq!(
        plan(&running, &config(&[("HDMI-A-1", screen(PGM, Full))])).update,
        Vec::<String>::new()
    );
}

#[test]
fn apply_brings_the_screens_and_receivers_to_each_config() {
    use VideoBandwidth::*;
    let count = Arc::new(Count::default());
    let s = Screens::new(count.clone(), libraries());
    s.apply(&config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(PGM, Full)),
    ]));
    assert_eq!(*count.screens.lock().unwrap(), ["HDMI-A-1", "HDMI-A-2"]);
    assert_eq!(
        *count.feeds.lock().unwrap(),
        [feed(PGM, Full)],
        "one receiver"
    );
    let r = s.receivers();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].source.as_deref(), r[0].bandwidth), (PGM, Full));
    assert_eq!(r[0].screens, ["HDMI-A-1", "HDMI-A-2"]);
    assert_eq!(r[0].connected, None);
    let first = s.screen("HDMI-A-1").unwrap();
    let second = s.screen("HDMI-A-2").unwrap();
    let pgm = s.lock().feeders[&feed(PGM, Full)].clone();
    let (g, sinks) = pgm.sinks.get();
    assert_eq!(g, 1);
    assert!(Arc::ptr_eq(&sinks[0], &first.sink) && Arc::ptr_eq(&sinks[1], &second.sink));
    // the same config again changes nothing: no thread, no new sinks
    s.apply(&config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(PGM, Full)),
    ]));
    assert_eq!(count.screens.lock().unwrap().len(), 2);
    assert_eq!(count.feeds.lock().unwrap().len(), 1);
    assert_eq!(pgm.sinks.generation(), 1);
    // the second screen moves to another source: its own receiver, the first plays on
    let mut louder = screen(PGM, Full);
    louder.audio.gain_db = 6.0;
    s.apply(&config(&[
        ("HDMI-A-1", louder.clone()),
        ("HDMI-A-2", screen(IK, Full)),
    ]));
    assert_eq!(
        count.screens.lock().unwrap().len(),
        2,
        "updated, not restarted"
    );
    assert_eq!(
        *first.config.borrow(),
        louder,
        "the new settings reach it live"
    );
    assert!(Arc::ptr_eq(&s.screen("HDMI-A-2").unwrap(), &second));
    assert_eq!(second.config.borrow().video.ndi_source.as_deref(), IK);
    assert_eq!(count.feeds.lock().unwrap().last(), Some(&feed(IK, Full)));
    let (g, sinks) = pgm.sinks.get();
    assert!(g == 2 && sinks.len() == 1 && Arc::ptr_eq(&sinks[0], &first.sink));
    assert!(
        pgm.running.load(Ordering::Relaxed),
        "the shared one keeps running"
    );
    let r = s.receivers();
    assert_eq!(
        r.iter().map(|r| r.screens.clone()).collect::<Vec<_>>(),
        [vec!["HDMI-A-2".to_string()], vec!["HDMI-A-1".to_string()]],
        "in source order: interkom, program"
    );
    // a screen disabled and one removed stop; their receivers with them
    let mut off = louder.clone();
    off.enabled = false;
    let ik = s.lock().feeders[&feed(IK, Full)].clone();
    s.apply(&config(&[("HDMI-A-1", off)]));
    assert!(!first.running.load(Ordering::Relaxed));
    assert!(!second.running.load(Ordering::Relaxed));
    assert!(s.running().is_empty());
    assert!(s.screen("HDMI-A-1").is_none());
    assert!(!pgm.running.load(Ordering::Relaxed) && !ik.running.load(Ordering::Relaxed));
    assert!(pgm.sinks.get().1.is_empty());
    assert!(s.receivers().is_empty());
    // enabled again: a new screen (its lease was freed with the old one's threads)
    s.apply(&config(&[("HDMI-A-1", louder)]));
    let again = s.screen("HDMI-A-1").unwrap();
    assert!(!Arc::ptr_eq(&again, &first));
    assert_eq!(count.screens.lock().unwrap().len(), 3);
    assert_ne!(s.lock().feeders[&feed(PGM, Full)].id, pgm.id);
    s.stop_all();
    assert!(!again.running.load(Ordering::Relaxed));
    assert!(!s.lock().feeders[&feed(PGM, Full)]
        .running
        .load(Ordering::Relaxed));
}

#[test]
fn a_screen_reports_its_counters_output_and_rates() {
    let s = Screen::new("HDMI-A-2", ScreenConfig::default());
    let st = s.status();
    assert_eq!(st.health, Health::Ok, "judged later");
    assert!(st.enabled && !st.ndi_connected && st.output.is_none());
    assert_eq!(st.sound_delay_ms, None);
    let c = s.counters();
    c.set_source(PGM.map(str::to_string));
    c.set_receive(Some(("UYVY_BGRA", VideoBandwidth::Preview)));
    c.set_output(Some("/dev/dri/card0 HDMI-A-2 1920x1080@50".into()));
    c.set_output_format(Some("UYVY"));
    c.set_ndi_frame(Some((1280, 720)));
    c.av_offset_us.store(-1500, Ordering::Relaxed);
    c.sound_delay_us.store(123_500, Ordering::Relaxed);
    c.sound_rate_mppm.store(12_300, Ordering::Relaxed);
    c.picture_delay_us.store(97_250, Ordering::Relaxed);
    c.picture_hold_us.store(72_500, Ordering::Relaxed);
    c.limiter_reduction_mdb.store(-3250, Ordering::Relaxed);
    Counters::add(&c.video_presented, 7);
    s.rates.lock().unwrap().video_presented_fps = 50.0;
    let st = s.status();
    assert!(st.ndi_connected);
    assert_eq!(st.ndi_source_name.as_deref(), PGM);
    assert_eq!(st.ndi_color.as_deref(), Some("UYVY_BGRA"));
    assert_eq!(st.ndi_frame.as_deref(), Some("1280x720"));
    assert_eq!(st.ndi_bandwidth, Some(VideoBandwidth::Preview));
    assert_eq!(
        st.output.as_deref(),
        Some("/dev/dri/card0 HDMI-A-2 1920x1080@50")
    );
    assert_eq!(st.output_format.as_deref(), Some("UYVY"));
    assert_eq!(st.av_offset_ms, -1.5);
    assert_eq!(st.sound_delay_ms, Some(123.5));
    assert_eq!(st.sound_rate_ppm, 12.3);
    assert_eq!(st.picture_delay_ms, Some(97.25));
    assert_eq!(st.picture_hold_ms, 72.5);
    assert_eq!(st.limiter_reduction_db, -3.25);
    assert_eq!(st.totals.video_presented, 7);
    assert_eq!(st.rates.video_presented_fps, 50.0);
    assert_eq!(st.window, None);
}

#[tokio::test]
async fn follow_applies_each_config_until_the_sender_goes() {
    let count = Arc::new(Count::default());
    let s = Screens::new(count.clone(), libraries());
    let (tx, rx) = watch::channel(Config::default());
    let task = tokio::spawn(s.clone().follow(rx));
    tx.send(config(&[
        ("HDMI-A-1", ScreenConfig::default()),
        ("HDMI-A-2", ScreenConfig::default()),
    ]))
    .unwrap();
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("follow ends with its sender")
        .unwrap();
    assert_eq!(*count.screens.lock().unwrap(), ["HDMI-A-1", "HDMI-A-2"]);
    assert_eq!(
        name(&feed(None, VideoBandwidth::Full)),
        "the fleet default (full stream, sdk)"
    );
    assert_eq!(
        name(&feed(PGM, VideoBandwidth::Preview)),
        "STRIH-SNV (program) (preview stream, sdk)"
    );
}

/// Wait up to 3 s for `done`.
fn eventually(done: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    done()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_screens_and_receivers_threads_end_and_let_go_of_it() {
    let s = Screen::new("HDMI-A-1", ScreenConfig::default());
    s.running.store(false, Ordering::Relaxed);
    Threads.screen(&s);
    let f = Feeder::new(feed(PGM, VideoBandwidth::Full), &libraries());
    f.running.store(false, Ordering::Relaxed);
    Threads.feed(&f);
    // the video and sound threads and the rates task each held the screen's parts
    let (sink, rates, sinks) = (s.sink.clone(), s.rates.clone(), f.sinks.clone());
    drop((s, f));
    tokio::task::spawn_blocking(move || {
        assert!(
            eventually(|| Arc::strong_count(&sink) == 1),
            "the threads ended"
        );
        assert!(
            eventually(|| Arc::strong_count(&rates) == 1),
            "the rates ended"
        );
        assert!(
            eventually(|| Arc::strong_count(&sinks) == 1),
            "the input ended"
        );
    })
    .await
    .unwrap();
}

#[test]
fn a_receiver_with_no_screen_waits_and_ends_when_stopped() {
    let sinks: Arc<Sinks> = Arc::default();
    let connected: Arc<Mutex<Option<String>>> = Arc::default();
    let running = Arc::new(AtomicBool::new(true));
    let t = {
        let (s, c, r) = (sinks.clone(), connected.clone(), running.clone());
        std::thread::spawn(move || {
            let libraries = libraries();
            let sdk = &libraries.receiver(VideoLibrary::Sdk);
            crate::pipeline::run_feed(1, VideoSettings::default(), sdk, s, c, r)
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(!t.is_finished(), "it waits for a screen");
    assert_eq!(*connected.lock().unwrap(), None, "and connects to nothing");
    running.store(false, Ordering::Relaxed);
    assert!(eventually(|| t.is_finished()));
    t.join().unwrap();
}

#[test]
fn a_screen_on_a_missing_card_retries_and_ends_when_stopped() {
    let mut c = ScreenConfig::default();
    c.output.card = "/dev/dri/no-such-card".into();
    let s = Screen::new("HDMI-A-1", c);
    let t = {
        let (sink, running) = (s.sink.clone(), s.running.clone());
        std::thread::spawn(move || {
            crate::pipeline::run_video(
                "HDMI-A-1".into(),
                sink.config.clone(),
                sink.shared.clone(),
                sink.arrivals.clone(),
                sink.counters.clone(),
                running,
            )
        })
    };
    // a failed open: the input stops waiting for a format (BGRX), no output is named
    assert!(eventually(
        || s.sink.shared.output() == crate::pipeline::OutputKind::Rgb
    ));
    assert_eq!(s.counters().output(), None);
    s.running.store(false, Ordering::Relaxed);
    assert!(
        eventually(|| t.is_finished()),
        "the retry ends with the screen"
    );
    t.join().unwrap();
}

#[test]
fn a_screen_without_sound_keeps_its_device_closed_until_stopped() {
    let mut c = ScreenConfig::default();
    c.audio.source = crate::config::AudioSource::Off;
    let s = Screen::new("HDMI-A-1", c);
    let t = {
        let (sink, running) = (s.sink.clone(), s.running.clone());
        std::thread::spawn(move || {
            crate::audio::run_output(
                sink.config.clone(),
                sink.queue.clone(),
                sink.counters.clone(),
                running,
            )
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!t.is_finished());
    assert!(!s.sink.queue.playing.load(Ordering::Relaxed));
    s.running.store(false, Ordering::Relaxed);
    assert!(eventually(|| t.is_finished()));
    t.join().unwrap();
}

#[test]
fn apply_gives_each_screen_to_its_receiver_also_when_moved_away_and_back() {
    // vstack#67 review: the supervisor alone knows the assignment, so a screen moved away and
    // back before its receiver looked is still that receiver's.
    use VideoBandwidth::*;
    let s = Screens::new(Arc::new(Count::default()), libraries());
    let both = config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(PGM, Full)),
    ]);
    s.apply(&both);
    let pgm = s.lock().feeders[&feed(PGM, Full)].clone();
    let (a, b) = (s.screen("HDMI-A-1").unwrap(), s.screen("HDMI-A-2").unwrap());
    assert_eq!(
        (a.sink.owner.assigned(), b.sink.owner.assigned()),
        (pgm.id, pgm.id)
    );
    s.apply(&config(&[
        ("HDMI-A-1", screen(PGM, Full)),
        ("HDMI-A-2", screen(IK, Full)),
    ]));
    let ik = s.lock().feeders[&feed(IK, Full)].clone();
    assert_eq!(
        (a.sink.owner.assigned(), b.sink.owner.assigned()),
        (pgm.id, ik.id)
    );
    s.apply(&both);
    assert_eq!(
        b.sink.owner.assigned(),
        pgm.id,
        "back to the program receiver"
    );
}

/// vstack#154: an off and on tries a library that failed again. A second on changes nothing: the SDK has a
/// picture that it would end.
#[test]
fn only_an_off_forgets_that_a_library_failed() {
    let s = Screens::new(Arc::new(Count::default()), libraries());
    s.apply(&two_with_nstack());
    let problems = || {
        s.receivers()
            .into_iter()
            .map(|r| r.library_problem.is_some())
    };
    fails(&s, "A");
    let list = s.libraries.list(VideoLibrary::Nstack);
    list.for_search(|_| Err("no file"));
    s.set_power(PowerState::On);
    assert!(problems().eq([true, false]) && list.problem().is_some());
    s.set_power(PowerState::Off);
    assert_eq!(list.problem(), None);
    s.set_power(PowerState::On);
    assert!(problems().eq([false, false]));
}

/// Screens A and B show a source each, with nstack.
fn two_with_nstack() -> Config {
    let of = |source| {
        let mut c = screen(Some(source), VideoBandwidth::Full);
        c.video.library = VideoLibrary::Nstack;
        c
    };
    config(&[("A", of("ONE")), ("B", of("TWO"))])
}

/// nstack gives nothing to the receiver of this screen.
fn fails(s: &Screens, key: &str) {
    let st = s.lock();
    let feeds = |f: &&Arc<Feeder>| f.screens.lock().unwrap().iter().any(|k| k == key);
    let feeder = st.feeders.values().find(feeds).unwrap();
    feeder.library.for_search(|_| Err("no receiver"));
}

/// vstack#154: whoever sets a screen to nstack wants it tried, also by the screens that have it.
#[test]
fn a_screen_that_gets_nstack_has_it_tried_again() {
    let s = Screens::new(Arc::new(Count::default()), libraries());
    let two = two_with_nstack();
    s.apply(&two);
    fails(&s, "B");
    let refused = |s: &Screens| s.receivers().iter().any(|r| r.library_problem.is_some());
    s.apply(&two);
    assert!(refused(&s), "nothing new");
    let mut three = two.clone();
    three.screens.insert("C".into(), two.screens["A"].clone());
    s.apply(&three);
    assert!(!refused(&s));
}

/// vstack#75: off stops every screen and receiver and keeps the config; on brings it back
/// (launching anew); an off set before the first config starts nothing at all.
#[test]
fn off_stops_every_screen_and_receiver_and_on_brings_them_back() {
    let count = Arc::new(Count::default());
    let s = Screens::new(count.clone(), libraries());
    s.set_power(PowerState::Off);
    assert_eq!(s.power(), PowerState::Off);
    let cfg = config(&[
        (
            "HDMI-A-1",
            screen(Some("STRIH-SNV (program)"), VideoBandwidth::Full),
        ),
        (
            "HDMI-A-2",
            screen(Some("STRIH-SNV (program)"), VideoBandwidth::Full),
        ),
    ]);
    s.apply(&cfg);
    assert!(s.running().is_empty() && s.receivers().is_empty());
    assert!(
        count.screens.lock().unwrap().is_empty(),
        "nothing ever launched while off"
    );
    s.set_power(PowerState::On);
    assert_eq!(s.running().len(), 2);
    assert_eq!(s.receivers().len(), 1);
    let first: Vec<_> = s.running();
    s.set_power(PowerState::Off);
    assert!(s.running().is_empty() && s.receivers().is_empty());
    assert!(
        first.iter().all(|sc| !sc.running.load(Ordering::Relaxed)),
        "their threads end"
    );
    s.set_power(PowerState::On);
    assert_eq!(s.running().len(), 2);
    // the effective config: off darkens every screen, on is the config itself
    assert_eq!(effective(&cfg, PowerState::On), cfg);
    assert!(effective(&cfg, PowerState::Off)
        .screens
        .values()
        .all(|c| !c.enabled));
}

/// vstack#75 review: the config is read under the screens' lock, so the one read last is the
/// one that runs and is kept for on.
#[test]
fn apply_latest_runs_and_keeps_the_config_read_under_the_lock() {
    let s = Screens::new(Arc::new(Count::default()), libraries());
    let one = config(&[("HDMI-A-1", screen(PGM, VideoBandwidth::Full))]);
    let two = config(&[
        ("HDMI-A-1", screen(IK, VideoBandwidth::Full)),
        ("HDMI-A-2", screen(IK, VideoBandwidth::Full)),
    ]);
    s.apply(&one);
    // the read waits for the lock: while it is held here, no read comes (a read outside the
    // lock would arrive within the wait); let go, the read and the apply end (bounded waits)
    let (read_tx, read_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let (start_tx, start_rx) = std::sync::mpsc::channel();
    let held = s.lock();
    {
        let (s, two) = (s.clone(), two.clone());
        std::thread::spawn(move || {
            start_tx.send(()).unwrap();
            s.apply_latest(|| {
                read_tx.send(()).unwrap();
                two
            });
            done_tx.send(()).unwrap();
        });
    }
    // the thread runs: a read outside the lock comes at once after this
    start_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the thread started");
    assert!(
        read_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "read while the lock was held elsewhere"
    );
    drop(held);
    read_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("read once the lock was let go");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("applied");
    assert_eq!(s.running().len(), 2);
    s.set_power(PowerState::Off);
    s.set_power(PowerState::On);
    assert_eq!(s.running().len(), 2, "on brings back the config read last");
    assert_eq!(s.receivers()[0].source.as_deref(), IK);
}
