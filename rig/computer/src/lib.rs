//! How busy and how hot the processor and the graphics card of the computer are, and how full its memory
//! is (vstack#203, from vswitcher `e0e8e17`). What nobody knows is `None`, never 0.
//!
//! A program keeps one [`Computer`] and asks it [`Computer::now`] when somebody wants to see it. Asking
//! reads files of the kernel and asks the driver of the card, so it does not belong into a thread that
//! has a picture to deliver.
//!
//! | Value | From |
//! |---|---|
//! | processor, percent | `/proc/stat`, since the question before |
//! | processor, °C | hwmon: `coretemp` (`Package id 0`) of Intel, `k10temp` (`Tctl`) of AMD |
//! | card, both | NVML where NVIDIA's driver is, otherwise `gpu_busy_percent` and the hwmon `amdgpu` (`edge`) of AMD |
//! | memory, percent | `/proc/meminfo` |
//!
//! Where both makers' cards are, NVIDIA's is the card. A card of Intel says neither value.

use std::fs;
use std::path::{Path, PathBuf};

mod nvidia;

/// The sensors that say how hot the processor is, by the names of their driver and of the value.
const PROCESSORS: [(&str, &str); 2] = [("coretemp", "Package id 0"), ("k10temp", "Tctl")];

/// How it is now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Now {
    pub processor: Load,
    pub card: Load,
    /// What the kernel gives back when somebody needs it is not taken.
    pub memory_percent: Option<u32>,
}

/// How busy and how hot a part of the computer is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    pub percent: Option<u32>,
    pub celsius: Option<u32>,
}

/// The computer that one asks.
#[derive(Debug)]
pub struct Computer {
    root: PathBuf,
    /// At the question before.
    cores: Option<Cores>,
    nvidia: nvidia::Card,
}

impl Default for Computer {
    fn default() -> Self {
        Self::new()
    }
}

impl Computer {
    /// The one this program runs on.
    pub fn new() -> Self {
        Self::at("/")
    }

    /// One whose `proc` and `sys` are in another folder, for tests.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cores: None,
            nvidia: nvidia::Card::default(),
        }
    }

    /// How busy the processor is counts from the question before. So the first answer does not know it,
    /// and after a long pause it is that of the whole pause: then take a new [`Computer`].
    pub fn now(&mut self) -> Now {
        let cores = self.read("proc/stat").as_deref().and_then(Cores::read);
        let before = std::mem::replace(&mut self.cores, cores);
        let hwmon = self.root.join("sys/class/hwmon");
        let mut sensors = PROCESSORS.iter();
        Now {
            processor: Load {
                percent: cores
                    .zip(before)
                    .and_then(|(now, before)| now.since(before)),
                celsius: sensors.find_map(|(driver, label)| celsius(&hwmon, driver, label)),
            },
            card: match self.nvidia.now(&self.root) {
                Some(load) => load,
                None => amd(&self.root.join("sys/class/drm")),
            },
            memory_percent: self.read("proc/meminfo").and_then(|text| taken(&text)),
        }
    }

    fn read(&self, file: &str) -> Option<String> {
        read(&self.root.join(file))
    }
}

/// Without the end of the line.
fn read(file: &Path) -> Option<String> {
    Some(fs::read_to_string(file).ok()?.trim_end().into())
}

/// What is in a folder, always in the same order.
fn entries(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut entries: Vec<_> = entries.map(|entry| entry.path()).collect();
    entries.sort();
    entries
}

/// The first card of AMD.
fn amd(cards: &Path) -> Load {
    let mut cards = entries(cards).into_iter().map(|card| card.join("device"));
    let Some(card) = cards.find(|card| card.join("gpu_busy_percent").exists()) else {
        return Load::default();
    };
    Load {
        percent: read(&card.join("gpu_busy_percent")).and_then(|text| text.parse().ok()),
        celsius: celsius(&card.join("hwmon"), "amdgpu", "edge"),
    }
}

/// What a sensor says. The numbers of the folders differ from start to start, only the names stay.
fn celsius(hwmon: &Path, driver: &str, label: &str) -> Option<u32> {
    let is = |file: &Path, name: &str| read(file).is_some_and(|text| text == name);
    let folders = entries(hwmon).into_iter();
    // Two processors have two folders with the name of one driver. Those of AMD also have the same label:
    // it is the first folder's then.
    let folders = folders.filter(|folder| is(&folder.join("name"), driver));
    let mut files = folders.flat_map(|folder| entries(&folder));
    let input = files.find_map(|file| {
        let sensor = file.file_name()?.to_str()?.strip_suffix("_label")?;
        is(&file, label).then(|| file.with_file_name(format!("{sensor}_input")))
    })?;
    let thousandths: u32 = read(&input)?.parse().ok()?;
    Some(thousandths / 1000)
}

/// The number at a name in one of the lists of the kernel, as `MemTotal:  15126068 kB`.
fn number(text: &str, name: &str) -> Option<u64> {
    let mut lines = text.lines().filter_map(|line| line.split_once(':'));
    let (_, value) = lines.find(|(at, _)| *at == name)?;
    value.split_whitespace().next()?.parse().ok()
}

/// How much of the memory is taken, in percent, from `/proc/meminfo`.
fn taken(text: &str) -> Option<u32> {
    let all = number(text, "MemTotal").filter(|all| *all > 0)?;
    let free = number(text, "MemAvailable")?.min(all);
    u32::try_from((all - free) * 100 / all).ok()
}

/// What the cores have done since the computer started, together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cores {
    all: u64,
    idle: u64,
}

impl Cores {
    /// From the first line of `/proc/stat`: user, nice, system, idle, iowait, irq, softirq, steal, and
    /// twice what is in the first two already.
    fn read(text: &str) -> Option<Self> {
        let numbers = text.lines().next()?.strip_prefix("cpu ")?;
        let numbers = numbers.split_whitespace().take(8);
        let numbers: Vec<u64> = numbers.map(str::parse).collect::<Result<_, _>>().ok()?;
        let [_, _, _, idle, waits, ..] = numbers[..] else {
            return None;
        };
        Some(Self {
            all: numbers.iter().sum(),
            idle: idle + waits,
        })
    }

    /// How busy they were, in percent.
    fn since(self, before: Self) -> Option<u32> {
        let all = self.all.checked_sub(before.all).filter(|all| *all > 0)?;
        let idle = self.idle.saturating_sub(before.idle).min(all);
        u32::try_from((all - idle) * 100 / all).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "cpu  100 20 30 800 50 4 6 0 90 10\ncpu0 1 2 3 4 5 6 7 8 9 10\n";

    #[test]
    fn the_cores_are_busy_when_they_are_not_idle() {
        let before = Cores::read(START).unwrap();
        assert_eq!(
            before,
            Cores {
                all: 1010,
                idle: 850
            }
        );
        let after = |busy, idle, waits| {
            let text = format!(
                "cpu  {} 20 30 {} {} 4 6 0 0 0",
                100 + busy,
                800 + idle,
                50 + waits
            );
            Cores::read(&text).unwrap().since(before)
        };
        assert_eq!(after(24, 70, 6), Some(24));
        assert_eq!(after(100, 0, 0), Some(100));
        assert_eq!(after(0, 0, 0), None, "no time passed");
        assert_eq!(before.since(Cores { all: 2000, idle: 0 }), None);
        for wrong in ["", "cpu0 1 2 3 4 5", "cpu  1 2 3 4", "cpu  1 2 x 4 5"] {
            assert_eq!(Cores::read(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn the_memory_is_taken_when_nobody_else_can_have_it() {
        let text =
            |free| format!("MemTotal: 15000 kB\nMemFree: 10 kB\nMemAvailable:   {free} kB\n");
        assert_eq!(taken(&text("3000")), Some(80));
        assert_eq!(taken(&text("0")), Some(100));
        assert_eq!(taken(&text("16000")), Some(0));
        for wrong in [
            "",
            "MemTotal: 0 kB\nMemAvailable: 0 kB",
            "MemTotal: 5 kB",
            &text("x"),
        ] {
            assert_eq!(taken(wrong), None, "{wrong}");
        }
    }
}
