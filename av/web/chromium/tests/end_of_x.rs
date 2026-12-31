//! The real Chromium loses its X server while the card is on trial. No card is needed for it, because no page
//! answers, so nothing is drawn. Chromium takes the program with it, so each start is a process of its own.
//!
//! In `av/web/chromium`: `CEF_PATH=~/cef cargo test --test end_of_x`

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs};

use web_chromium::{Setup, Wishes};
use web_source::{Shot, Size, Wall, Wanted};

const LONG: Duration = Duration::from_secs(20);

struct Nobody;

impl Wall for Nobody {
    fn show(&mut self, name: &str, _: &str, _: &Shot, _: i64) -> anyhow::Result<()> {
        panic!("{name} has a picture, and no page answered");
    }

    fn keep_only(&mut self, _: &dyn Fn(&str) -> bool) {}
}

/// The program with one page.
fn draw(store: PathBuf, address: String) -> ExitCode {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::io::stdout)
        .init();
    // They are where the program is, and the tests are somewhere deeper.
    let own = env::current_exe().unwrap();
    let files = (own.ancestors()).find(|place| place.join("icudtl.dat").exists());
    let setup = Setup {
        store,
        files: Some(files.expect("the files of Chromium").into()),
        on_processor: false,
        size: Size {
            width: 640,
            height: 360,
        },
    };
    let wishes = Wishes::default();
    let page = Wanted {
        address,
        zoom: 100,
        reloads: 0,
    };
    wishes.set([("pre".into(), page)].into());
    let Err(why) = web_chromium::run(&setup, &wishes, Nobody, None);
    println!("{why:#}");
    ExitCode::from(7)
}

/// What runs ends with the test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    fn end(&mut self) -> ExitStatus {
        let mut end = None;
        wait("the end of the program", || {
            end = self.0.try_wait().unwrap();
            end.is_some()
        });
        end.unwrap()
    }
}

/// An X server on this display, or on one that is free.
fn x(display: Option<&str>) -> (Running, String) {
    let mut x = Command::new("Xvfb");
    x.args(display)
        .args(["-displayfd", "1", "-noreset", "-screen", "0", "640x360x24"]);
    // It complains about each key it does not know.
    x.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut x = Running(x.spawn().expect("Xvfb"));
    let mut number = String::new();
    let mut said = BufReader::new(x.0.stdout.take().unwrap());
    said.read_line(&mut number).unwrap();
    assert!(!number.is_empty(), "Xvfb does not start");
    (x, format!(":{}", number.trim()))
}

fn wait(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < LONG, "{what} does not come");
        sleep(Duration::from_millis(20));
    }
}

/// When the trial that is open began.
fn began(store: &Path) -> Option<SystemTime> {
    let file = fs::metadata(store.join("card-in-doubt")).ok()?;
    Some(file.modified().unwrap())
}

fn main() -> ExitCode {
    if let Some(code) = web_chromium::helper() {
        return code;
    }
    if let (Some(store), Ok(address)) = (env::var_os("STORE"), env::var("ADDRESS")) {
        return draw(store.into(), address);
    }
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path();
    // It takes every connection and answers nothing.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", server.local_addr().unwrap());
    let (screen, display) = x(None);
    let start = || {
        let mut program = Command::new(env::current_exe().unwrap());
        program.env("STORE", store).env("ADDRESS", &address);
        Running(program.env("DISPLAY", &display).spawn().unwrap())
    };

    // X ends while no page answers.
    let ends = |screen: Running| {
        let last = began(store);
        let mut program = start();
        wait("the trial of the card", || began(store) > last);
        drop(screen);
        println!("{}", program.end());
    };
    ends(screen);
    println!("Without X the program does not start, and that says nothing about the card.");
    let first = began(store);
    assert!(!start().end().success());
    assert_eq!(began(store), first);
    println!("With X the card is tried again, twice.");
    ends(x(Some(&display)).0);
    ends(x(Some(&display)).0);
    println!("X ended three times without a picture in between, so now the processor draws.");
    let _program = start();
    wait("the processor", || began(store).is_none());
    ExitCode::SUCCESS
}
