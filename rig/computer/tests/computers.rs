//! Folders laid out as on computers that are in use. Only the one with NVIDIA's driver in it asks the card of
//! this one, if there is any.

use std::fs;
use std::path::Path;

use rig_computer::{Computer, Load, Now};
use tempfile::TempDir;

fn computer(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (file, text) in files {
        write(root.path(), file, text);
    }
    root
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{text}\n")).unwrap();
}

/// A Ryzen with its Radeon, as stream-pp on 30.12.2026.
const AMD: &[(&str, &str)] = &[
    ("proc/stat", "cpu  1000 0 0 9000 0 0 0 0 0 0\ncpu0 1 2"),
    (
        "proc/meminfo",
        "MemTotal:       15178732 kB\nMemFree:         2231048 kB\nMemAvailable:   11305720 kB",
    ),
    ("sys/class/hwmon/hwmon0/name", "ADP1"),
    ("sys/class/hwmon/hwmon1/name", "acpitz_0"),
    ("sys/class/hwmon/hwmon1/temp1_input", "74000"),
    ("sys/class/hwmon/hwmon4/name", "nvme"),
    ("sys/class/hwmon/hwmon4/temp1_label", "Composite"),
    ("sys/class/hwmon/hwmon4/temp1_input", "42850"),
    ("sys/class/hwmon/hwmon6/name", "k10temp"),
    ("sys/class/hwmon/hwmon6/temp1_label", "Tctl"),
    ("sys/class/hwmon/hwmon6/temp1_input", "74500"),
    ("sys/class/drm/card1/device/vendor", "0x1002"),
    ("sys/class/drm/card1/device/gpu_busy_percent", "9"),
    ("sys/class/drm/card1/device/hwmon/hwmon7/name", "amdgpu"),
    (
        "sys/class/drm/card1/device/hwmon/hwmon7/temp1_label",
        "edge",
    ),
    (
        "sys/class/drm/card1/device/hwmon/hwmon7/temp1_input",
        "58000",
    ),
    ("sys/class/drm/version", "drm 1.1.0 20060810"),
];

fn load(percent: u32, celsius: u32) -> Load {
    Load {
        percent: Some(percent),
        celsius: Some(celsius),
    }
}

#[test]
fn a_computer_of_amd_tells_everything() {
    let root = computer(AMD);
    let mut asked = Computer::at(root.path());
    let first = asked.now();
    assert_eq!(
        first,
        Now {
            processor: Load {
                percent: None,
                celsius: Some(74)
            },
            card: load(9, 58),
            memory_percent: Some(25),
        },
        "how busy the processor is takes two questions"
    );
    write(root.path(), "proc/stat", "cpu  1030 0 0 9070 0 0 0 0 0 0");
    write(root.path(), "sys/class/hwmon/hwmon6/temp1_input", "95125");
    let second = asked.now();
    assert_eq!(second.processor, load(30, 95));
    write(root.path(), "proc/stat", "cpu  1080 0 0 9120 0 0 0 0 0 0");
    assert_eq!(asked.now().processor.percent, Some(50), "since the second");
}

/// The cores of an Intel have sensors beside that of the whole, and a second processor has a driver of
/// the same name.
#[test]
fn of_an_intel_the_whole_processor_counts() {
    let root = computer(&[
        ("sys/class/hwmon/hwmon3/name", "coretemp"),
        ("sys/class/hwmon/hwmon3/temp1_label", "Package id 1"),
        ("sys/class/hwmon/hwmon3/temp1_input", "41000"),
        ("sys/class/hwmon/hwmon5/name", "coretemp"),
        ("sys/class/hwmon/hwmon5/temp1_label", "Package id 0"),
        ("sys/class/hwmon/hwmon5/temp1_input", "62000"),
        ("sys/class/hwmon/hwmon5/temp2_label", "Core 0"),
        ("sys/class/hwmon/hwmon5/temp2_input", "71000"),
        ("sys/class/drm/card0/device/vendor", "0x8086"),
    ]);
    let now = Computer::at(root.path()).now();
    let hot = Load {
        percent: None,
        celsius: Some(62),
    };
    assert_eq!(now.processor, hot);
    assert_eq!(now.card, Load::default(), "a card of Intel says nothing");
}

#[test]
fn the_first_of_two_cards_of_amd_is_the_card() {
    let mut files = AMD.to_vec();
    files.extend([
        ("sys/class/drm/card2/device/gpu_busy_percent", "80"),
        ("sys/class/drm/card2/device/hwmon/hwmon8/name", "amdgpu"),
        (
            "sys/class/drm/card2/device/hwmon/hwmon8/temp1_label",
            "edge",
        ),
        (
            "sys/class/drm/card2/device/hwmon/hwmon8/temp1_input",
            "80000",
        ),
    ]);
    let root = computer(&files);
    assert_eq!(Computer::at(root.path()).now().card, load(9, 58));
}

/// Whether it answers, as on dev1, or not, as in CI: the numbers of the small card in the processor would
/// be taken for those of the one that works.
#[test]
fn where_nvidia_is_no_other_card_is_the_card() {
    let root = computer(AMD);
    let radeon = "sys/class/drm/card1/device/hwmon/hwmon7/temp1_input";
    write(root.path(), radeon, "200000");
    assert_eq!(Computer::at(root.path()).now().card, load(9, 200));
    write(
        root.path(),
        "proc/driver/nvidia/version",
        "NVRM version: 580",
    );
    let told = Computer::at(root.path()).now().card.celsius;
    assert!(told.is_none_or(|hot| hot < 200), "{told:?}");
}

/// Never 0.
#[test]
fn what_nobody_knows_is_not_told() {
    let empty = tempfile::tempdir().unwrap();
    let mut asked = Computer::at(empty.path());
    assert_eq!([asked.now(), asked.now()], [Now::default(); 2]);

    let root = computer(AMD);
    let files = [
        "sys/class/hwmon/hwmon6/temp1_input",
        "sys/class/drm/card1/device/gpu_busy_percent",
        "sys/class/drm/card1/device/hwmon/hwmon7/temp1_input",
        "proc/meminfo",
        "proc/stat",
    ];
    for file in files {
        write(root.path(), file, "-1");
    }
    let mut asked = Computer::at(root.path());
    assert_eq!([asked.now(), asked.now()], [Now::default(); 2]);
}
