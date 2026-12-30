use super::*;
use crate::preview_layout::Rect;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};

/// A 2x2 monitor on a card whose rows are 12 bytes apart. It reads its page all the time, so that
/// page has to stay as it was when it was turned to.
#[derive(Default)]
struct Monitor {
    /// The page it reads, as it was when it was turned to.
    reads: Option<(usize, Vec<u8>)>,
    /// Every picture it showed.
    showed: Vec<Vec<u8>>,
    /// Fail the next turn.
    broken: bool,
    /// How often the card was given back.
    given_back: usize,
}

struct FakeCard {
    monitor: Arc<Mutex<Monitor>>,
    memory: [Vec<u8>; 2],
}

const PITCH: usize = 12;

impl FakeCard {
    fn new(monitor: &Arc<Mutex<Monitor>>) -> Self {
        Self {
            monitor: Arc::clone(monitor),
            memory: [vec![9; PITCH * 2], vec![9; PITCH * 2]],
        }
    }
}

impl Pages for FakeCard {
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)> {
        Ok((&mut self.memory[i], PITCH))
    }

    fn turn_to(&mut self, i: usize) -> Result<()> {
        let mut m = self.monitor.lock().unwrap();
        if let Some((read, was)) = &m.reads {
            assert_eq!(
                &self.memory[*read], was,
                "drawn into what the monitor reads"
            );
        }
        if m.broken {
            anyhow::bail!("no turn");
        }
        m.reads = Some((i, self.memory[i].clone()));
        m.showed.push(self.memory[i].clone());
        Ok(())
    }
}

impl Display for FakeCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a pretended card")
    }
}

impl Drop for FakeCard {
    fn drop(&mut self) {
        let mut m = self.monitor.lock().unwrap();
        m.given_back += 1;
        m.reads = None;
    }
}

/// A picture of one value.
fn all(rows: &[u8]) -> Part<'_> {
    let to = Rect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
    };
    Part::Pixels {
        rows,
        stride: 8,
        to,
    }
}

/// The owner, 26.12.2026: the camera's picture falls apart into lines. The monitor read the page the
/// picture was being drawn into, so its upper part was new and its lower part old.
#[test]
fn the_monitor_never_reads_a_page_that_is_being_drawn() {
    let monitor = Arc::default();
    let mut card = Card::new(FakeCard::new(&monitor));
    for picture in 1..=5 {
        card.show(&[all(&[picture; 16])]).unwrap();
        let m = monitor.lock().unwrap();
        let on = m.showed.last().unwrap();
        // the pixels, without the padding of each row
        assert_eq!(
            (&on[..8], &on[12..20]),
            (&[picture; 8][..], &[picture; 8][..])
        );
        assert_eq!(m.showed.len(), picture as usize);
    }
}

/// A 2x2 framebuffer with the console's text (9) on it, and a card that is refused while `refuse`
/// holds a reason. `asked` counts how often it was asked for. While `no_fb` is set the kernel has
/// made no framebuffer.
#[derive(Default)]
struct Rig {
    monitor: Arc<Mutex<Monitor>>,
    refuse: Arc<Mutex<Option<&'static str>>>,
    asked: Arc<Mutex<usize>>,
    no_fb: Arc<Mutex<bool>>,
}

impl Rig {
    fn screen(&self) -> (OperatorScreen<FakeCard>, std::fs::File) {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[9; 16], 0).unwrap();
        let (no_fb, of) = (Arc::clone(&self.no_fb), file.try_clone().unwrap());
        let open = move || {
            anyhow::ensure!(!*no_fb.lock().unwrap(), "no such device");
            Ok(FramebufferDisplay::over(of.try_clone()?, 2, 2, 8))
        };
        let (monitor, refuse) = (Arc::clone(&self.monitor), Arc::clone(&self.refuse));
        let asked = Arc::clone(&self.asked);
        let take = move |picture| {
            assert_eq!(picture, (2, 2));
            *asked.lock().unwrap() += 1;
            match *refuse.lock().unwrap() {
                Some(why) => anyhow::bail!(why),
                None => Ok(FakeCard::new(&monitor)),
            }
        };
        let screen = OperatorScreen::with_card(Box::new(open), Box::new(take));
        (screen, file)
    }

    fn asked(&self) -> usize {
        *self.asked.lock().unwrap()
    }
}

fn read(fb: &std::fs::File) -> [u8; 16] {
    let mut bytes = [0; 16];
    fb.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

const KMS: Option<ShownBy> = Some(ShownBy::Kms);
const FBDEV: Option<ShownBy> = Some(ShownBy::Fbdev);
const MEMORY: Option<ShownBy> = Some(ShownBy::Memory);

#[test]
fn the_picture_goes_to_the_card_and_the_console_under_it_is_black() {
    let rig = Rig::default();
    let (mut screen, fb) = rig.screen();
    assert_eq!((screen.dimensions(), screen.presenter()), ((2, 2), None));
    let now = Instant::now();
    for picture in 1..=3 {
        screen.show(&[all(&[picture; 16])], now).unwrap();
        assert_eq!(screen.presenter(), KMS);
        // black, so nothing old is left on the monitor when the program is killed
        assert_eq!(read(&fb), [0; 16]);
    }
    assert_eq!(rig.asked(), 1, "taken once");
    // what the console wrote since is gone when it has the monitor again
    fb.write_all_at(&[9; 16], 0).unwrap();
    drop(screen);
    assert_eq!(read(&fb), [0; 16]);
    let m = rig.monitor.lock().unwrap();
    assert_eq!((m.showed.len(), m.given_back), (3, 1));
}

#[test]
fn a_received_picture_covers_the_monitor() {
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let picture = screen.whole(&[5; 4], 1, 1, u32::from_le_bytes(*b"BGRA"));
    screen.show(&picture.parts(), Instant::now()).unwrap();
    let m = rig.monitor.lock().unwrap();
    // the rows are 12 bytes apart, the last 4 of each are no pixel
    let want = [
        [5, 5, 5, 5, 0, 0, 0, 0, 9, 9, 9, 9],
        [0, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9],
    ];
    assert_eq!(m.showed, [want.concat()]);
}

#[test]
fn a_refused_card_leaves_the_picture_in_the_framebuffer_and_is_asked_for_again() {
    let rig = Rig::default();
    *rig.refuse.lock().unwrap() = Some("another program has it");
    let (mut screen, fb) = rig.screen();
    let t0 = Instant::now();
    screen.show(&[all(&[1; 16])], t0).unwrap();
    assert_eq!((read(&fb), screen.presenter()), ([1; 16], FBDEV));
    *rig.refuse.lock().unwrap() = None;
    let just_before = t0 + ASK_AGAIN - Duration::from_millis(1);
    screen.show(&[all(&[2; 16])], just_before).unwrap();
    assert_eq!((read(&fb), screen.presenter()), ([2; 16], FBDEV));
    assert_eq!(rig.asked(), 1);
    screen.show(&[all(&[3; 16])], t0 + ASK_AGAIN).unwrap();
    assert_eq!((read(&fb), screen.presenter()), ([0; 16], KMS));
    assert_eq!(rig.asked(), 2);
}

#[test]
fn a_card_that_fails_is_given_back_and_taken_again_later() {
    let rig = Rig::default();
    let (mut screen, fb) = rig.screen();
    let t0 = Instant::now();
    screen.show(&[all(&[1; 16])], t0).unwrap();
    rig.monitor.lock().unwrap().broken = true;
    let failed = screen.show(&[all(&[2; 16])], t0);
    assert_eq!(failed.unwrap_err().to_string(), "no turn");
    assert_eq!(rig.monitor.lock().unwrap().given_back, 1);
    assert_eq!(screen.presenter(), None);
    rig.monitor.lock().unwrap().broken = false;
    // the next picture is on the monitor at once, the way it was before vstack#178
    screen.show(&[all(&[3; 16])], t0).unwrap();
    assert_eq!((read(&fb), screen.presenter()), ([3; 16], FBDEV));
    screen.show(&[all(&[4; 16])], t0 + ASK_AGAIN).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (2, KMS));
}

/// The log says why the picture can tear, once for each reason and not at every try.
#[test]
fn the_log_says_each_reason_once() {
    let out = tempfile::NamedTempFile::new().unwrap();
    let to = out.reopen().unwrap();
    let journal = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_writer(move || to.try_clone().unwrap())
        .finish();
    let warned = || {
        let log = std::fs::read_to_string(out.path()).unwrap();
        log.lines()
            .filter(|l| l.contains("where it can tear"))
            .count()
    };
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let mut now = Instant::now();
    let mut again = |refuse, broken| {
        *rig.refuse.lock().unwrap() = refuse;
        rig.monitor.lock().unwrap().broken = broken;
        now += ASK_AGAIN;
        let _ = screen.show(&[all(&[1; 16])], now);
        warned()
    };
    tracing::subscriber::with_default(journal, || {
        assert_eq!(
            (again(Some("busy"), false), again(Some("busy"), false)),
            (1, 1)
        );
        assert_eq!(again(Some("no monitor"), false), 2, "another reason");
        assert_eq!((again(None, true), again(None, true)), (3, 3), "it fails");
        assert_eq!((again(None, false), again(None, false)), (3, 3), "it works");
        assert_eq!(again(None, true), 4, "it fails after it worked");
    });
}

/// A card that shows its first picture and fails at the next one is taken again and again: that is
/// one fault, said once, and not one every 10 s.
#[test]
fn a_card_that_fails_after_its_first_picture_is_said_once() {
    let out = tempfile::NamedTempFile::new().unwrap();
    let to = out.reopen().unwrap();
    let journal = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_writer(move || to.try_clone().unwrap())
        .finish();
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let mut now = Instant::now();
    tracing::subscriber::with_default(journal, || {
        for _ in 0..4 {
            for broken in [false, true] {
                rig.monitor.lock().unwrap().broken = broken;
                let shown = screen.show(&[all(&[1; 16])], now);
                assert_eq!(shown.is_err(), broken);
            }
            now += ASK_AGAIN;
        }
    });
    assert_eq!(rig.asked(), 4);
    let log = std::fs::read_to_string(out.path()).unwrap();
    assert_eq!(log.matches("where it can tear").count(), 1, "{log}");
}

/// The box's connectors as the kernel lists them.
struct Drm(tempfile::TempDir);

impl Drm {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn set(&self, connector: &str, status: &str, enabled: &str) {
        let dir = self.0.path().join(connector);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("status"), status).unwrap();
        std::fs::write(dir.join("enabled"), enabled).unwrap();
    }

    fn dir(&self) -> &str {
        self.0.path().to_str().unwrap()
    }
}

/// The card drives the outputs it had when it was taken: a monitor that goes, comes, or moves to the
/// other connector gives it back to the kernel, which lights what is there.
#[test]
fn another_monitor_takes_the_card_anew() {
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let now = Instant::now();
    let given_back = || rig.monitor.lock().unwrap().given_back;
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    drm.set("card0-HDMI-A-2", "disconnected\n", "disabled\n");
    for picture in 1..=2 {
        screen.look_at_monitors(drm.dir());
        screen.show(&[all(&[picture; 16])], now).unwrap();
    }
    assert_eq!((rig.asked(), given_back()), (1, 0), "the same monitor");
    drm.set("card0-HDMI-A-1", "disconnected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!((given_back(), screen.presenter()), (1, None), "unplugged");
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    screen.show(&[all(&[3; 16])], now).unwrap();
    assert_eq!((rig.asked(), given_back()), (2, 1), "plugged in again");
    // The second one stays dark while the card is taken: the kernel lights it for its console only.
    drm.set("card0-HDMI-A-2", "connected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!(given_back(), 2, "a second monitor");
    // also when the card was refused just now: another monitor is another answer
    *rig.refuse.lock().unwrap() = Some("no monitor on it");
    screen.show(&[all(&[4; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (3, FBDEV));
    *rig.refuse.lock().unwrap() = None;
    assert_eq!(screen.look_at_monitors("/no/such/drm/dir"), None);
    screen.show(&[all(&[5; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (4, KMS));
}

/// What the two pages in memory hold.
fn in_memory(screen: &OperatorScreen<FakeCard>) -> Option<[Vec<u8>; 2]> {
    screen.memory.as_ref().map(|m| m.pages.pages.clone())
}

/// The owner, 30.12.2026: switching the monitor on must change nothing. The picture is drawn into
/// pages of the same size while there is none (vstack#207).
#[test]
fn without_a_monitor_the_picture_is_drawn_into_memory() {
    let rig = Rig::default();
    let (mut screen, fb) = rig.screen();
    let now = Instant::now();
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    assert_eq!(screen.look_at_monitors(drm.dir()), Some(vec![]));
    for picture in 1..=3 {
        screen.show(&[all(&[picture; 16])], now).unwrap();
        assert_eq!(screen.presenter(), MEMORY);
    }
    assert_eq!(in_memory(&screen), Some([vec![3; 16], vec![2; 16]]));
    assert_eq!((rig.asked(), read(&fb)), (0, [9; 16]), "nobody else's page");
    // switched on: the next picture is on it
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    let lit = screen.look_at_monitors(drm.dir());
    assert_eq!(lit, Some(vec!["card0-HDMI-A-1".to_string()]));
    screen.show(&[all(&[4; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (1, KMS));
    assert_eq!(in_memory(&screen), None);
    // and off again
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!(rig.monitor.lock().unwrap().given_back, 1);
    screen.show(&[all(&[5; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (1, MEMORY));
    assert_eq!(in_memory(&screen), Some([vec![5; 16], vec![0; 16]]));
}

/// A box that started without a monitor has no framebuffer (cam1, 30.12.2026). The kernel makes it
/// with the first monitor, in that monitor's size.
#[test]
fn the_first_monitor_of_a_box_gets_the_picture_in_its_own_size() {
    let rig = Rig::default();
    *rig.no_fb.lock().unwrap() = true;
    let (mut screen, _fb) = rig.screen();
    let now = Instant::now();
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!(
        (screen.dimensions(), screen.framebuffer()),
        ((1920, 1080), None)
    );
    let black = |(w, h)| Part::Black(Rect { x: 0, y: 0, w, h });
    screen.show(&[black(screen.dimensions())], now).unwrap();
    assert_eq!(screen.presenter(), MEMORY);
    let sizes = in_memory(&screen).unwrap().map(|page| page.len());
    assert_eq!(sizes, [1920 * 1080 * 4; 2]);
    // the monitor is there and its framebuffer is not: drawn, and said to be a fault
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    let failed = screen.show(&[black(screen.dimensions())], now).unwrap_err();
    assert_eq!(
        failed.to_string(),
        "the monitor on card0-HDMI-A-1 is there, the framebuffer is not: no such device"
    );
    assert_eq!((rig.asked(), screen.presenter()), (0, None));
    *rig.no_fb.lock().unwrap() = false;
    screen.look_at_monitors(drm.dir());
    let size = Some((2, 2));
    assert_eq!(
        (Some(screen.dimensions()), screen.framebuffer()),
        (size, size)
    );
    screen.show(&[all(&[1; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (1, KMS));
}

/// A framebuffer that comes in another size than the pages in memory, and its monitor is gone again.
#[test]
fn the_pages_in_memory_have_the_size_of_the_last_framebuffer() {
    let rig = Rig::default();
    *rig.no_fb.lock().unwrap() = true;
    let (mut screen, _fb) = rig.screen();
    let (now, nowhere) = (Instant::now(), "/no/such/drm/dir");
    screen.look_at_monitors(nowhere);
    // no list of connectors and no framebuffer: no graphics driver, so no monitor and no fault
    screen.show(&[all(&[1; 16])], now).unwrap();
    assert_eq!(screen.presenter(), MEMORY);
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    *rig.no_fb.lock().unwrap() = false;
    screen.look_at_monitors(drm.dir());
    screen.show(&[all(&[2; 16])], now).unwrap();
    assert_eq!(in_memory(&screen), Some([vec![2; 16], vec![0; 16]]));
}

/// The kernel leaves a monitor dark that is plugged in while a program has the card (vstack#178). It
/// is asked to light it when the card is taken, so a dark monitor gets the picture too.
#[test]
fn a_monitor_that_the_kernel_left_dark_gets_the_picture() {
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let now = Instant::now();
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    screen.show(&[all(&[1; 16])], now).unwrap();
    // moved to the other connector
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    drm.set("card0-HDMI-A-2", "connected\n", "disabled\n");
    assert_eq!(screen.look_at_monitors(drm.dir()), Some(vec![]));
    screen.show(&[all(&[2; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (2, KMS));
}

/// Another program has the card and the monitor stays dark: that is a fault, and no picture shown.
#[test]
fn a_monitor_that_stays_dark_is_a_fault() {
    let rig = Rig::default();
    *rig.refuse.lock().unwrap() = Some("another program has it");
    let (mut screen, fb) = rig.screen();
    let now = Instant::now();
    let drm = Drm::new();
    drm.set("card0-HDMI-A-2", "connected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    let failed = screen.show(&[all(&[1; 16])], now).unwrap_err();
    assert_eq!(
        failed.to_string(),
        "the monitor on card0-HDMI-A-2 is dark: the graphics card cannot be taken: another program has it"
    );
    assert_eq!((read(&fb), screen.presenter()), ([1; 16], None));
    // lit by now: the picture is on it
    drm.set("card0-HDMI-A-2", "connected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    screen.show(&[all(&[2; 16])], now).unwrap();
    assert_eq!((rig.asked(), screen.presenter()), (1, FBDEV));
}

/// What had the last picture says nothing of a monitor that came or went since, also while no new
/// picture arrives.
#[test]
fn a_monitor_that_comes_or_goes_leaves_no_old_presenter() {
    let rig = Rig::default();
    *rig.refuse.lock().unwrap() = Some("another program has it");
    let (mut screen, _fb) = rig.screen();
    let now = Instant::now();
    let drm = Drm::new();
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    screen.show(&[all(&[1; 16])], now).unwrap();
    screen.look_at_monitors(drm.dir());
    assert_eq!(screen.presenter(), MEMORY);
    drm.set("card0-HDMI-A-1", "connected\n", "enabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!(screen.presenter(), None);
    screen.show(&[all(&[2; 16])], now).unwrap();
    assert_eq!(screen.presenter(), FBDEV);
    drm.set("card0-HDMI-A-1", "disconnected\n", "disabled\n");
    screen.look_at_monitors(drm.dir());
    assert_eq!(screen.presenter(), None);
}

/// What `run` says in the log at `level`: a warning or not, and the words.
fn log_of(level: &str, run: impl FnOnce()) -> Vec<(bool, String)> {
    let out = tempfile::NamedTempFile::new().unwrap();
    let to = out.reopen().unwrap();
    let journal = tracing_subscriber::fmt()
        .with_env_filter(level)
        .with_ansi(false)
        .with_writer(move || to.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(journal, run);
    let log = std::fs::read_to_string(out.path()).unwrap();
    let words = |l: &str| l.split("preview: ").nth(1).unwrap().to_string();
    log.lines()
        .map(|l| (l.contains(" WARN "), words(l)))
        .collect()
}

/// While no picture comes nothing asks for the card, and a monitor that was plugged in while it was
/// held is dark: the kernel is asked to light it at once (review of vstack#207).
#[test]
fn a_dark_monitor_is_lit_also_while_no_picture_comes() {
    let rig = Rig::default();
    let (mut screen, _fb) = rig.screen();
    let drm = Drm::new();
    // the pretended framebuffer is a plain file, which cannot do it: that it was asked is in the log
    let mut asked = |status, enabled| {
        drm.set("card0-HDMI-A-1", status, enabled);
        let log = log_of("debug", || {
            screen.look_at_monitors(drm.dir());
        });
        log.iter()
            .filter(|(_, l)| l.starts_with("the console's outputs were not lit"))
            .count()
    };
    assert_eq!(asked("disconnected\n", "disabled\n"), 0, "nothing to light");
    assert_eq!(asked("connected\n", "disabled\n"), 1);
    assert_eq!(
        asked("connected\n", "disabled\n"),
        0,
        "once for each change"
    );
    asked("disconnected\n", "disabled\n");
    assert_eq!(asked("connected\n", "enabled\n"), 0, "lit already");
}

/// Where the picture goes is in the log, once for each change, a fault as a warning.
#[test]
fn the_log_says_where_the_picture_goes() {
    let rig = Rig::default();
    *rig.no_fb.lock().unwrap() = true;
    let drm = Drm::new();
    let said = log_of("info", || {
        let (mut screen, _fb) = rig.screen();
        let mut look = |status, enabled| {
            drm.set("card0-HDMI-A-1", status, enabled);
            screen.look_at_monitors(drm.dir());
            screen.look_at_monitors(drm.dir());
        };
        look("disconnected", "disabled");
        look("connected", "enabled");
        *rig.no_fb.lock().unwrap() = false;
        look("connected", "disabled");
        look("connected", "enabled");
        // a second one that stays dark
        drm.set("card0-HDMI-A-2", "connected\n", "disabled\n");
        screen.look_at_monitors(drm.dir());
        screen.look_at_monitors("/no/such/drm/dir");
    });
    let said: Vec<_> = said.iter().map(|(w, l)| (*w, l.as_str())).collect();
    let fault = "the monitor on card0-HDMI-A-1 is there, the framebuffer is not: no such device";
    assert_eq!(
        said,
        [
            (
                false,
                "no monitor; the picture is drawn into memory (vstack#207)"
            ),
            (true, fault),
            (false, "the monitor on card0-HDMI-A-1 is not lit yet"),
            (false, "the picture goes to the monitor on card0-HDMI-A-1"),
            (false, "the monitors cannot be read"),
        ]
    );
}
