//! The writer in a process of its own (`program.rs`).

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use card_encode::Settings;
use card_share::ShareName;

const NAME: &str = "vswitcher/crew";

/// Killed at the end, also when a test fails.
pub struct Writer {
    child: Child,
    pub name: ShareName,
    _base: tempfile::TempDir,
}

impl Writer {
    /// Draws the pictures `s` takes, `time` as the program's argument.
    pub fn new(program: &Path, s: &Settings, slots: usize, time: &str) -> Self {
        let base = tempfile::tempdir().expect("test directory");
        let mut child = Command::new(program)
            .args(["writer", NAME])
            .arg(base.path())
            .arg(format!("{:?}", s.input))
            .args([s.width as usize, s.height as usize, slots].map(|n| n.to_string()))
            .arg(time)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the program");
        let mut line = String::new();
        let mut out = BufReader::new(child.stdout.take().expect("its output"));
        out.read_line(&mut line).expect("its output");
        assert_eq!(line, "up\n");
        Self {
            child,
            name: ShareName::under(base.path(), NAME).expect("a name"),
            _base: base,
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
