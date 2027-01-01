//! `scan FOLDER`: opens every loop and photo in it, reads two pictures of each, and says which of
//! them cannot be used and what the others are.

use film_source::{Film, Picture};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Larger than every photo, so each comes with all its points.
const WHOLE: [u32; 2] = [u32::MAX; 2];

fn main() {
    let folder = std::env::args().nth(1).expect("scan FOLDER");
    let mut files = Vec::new();
    find(Path::new(&folder), &mut files);
    files.sort();
    let mut kinds: BTreeMap<String, u32> = BTreeMap::new();
    let mut wrong = 0;
    for file in &files {
        match look(file) {
            Ok(kind) => *kinds.entry(kind).or_default() += 1,
            Err(why) => {
                wrong += 1;
                println!("{why}");
            }
        }
    }
    println!("{} files, {wrong} cannot be used", files.len());
    for (kind, count) in kinds {
        println!("{count:5}  {kind}");
    }
}

fn find(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).expect("a folder") {
        let path = entry.expect("a file").path();
        let end = path.extension().unwrap_or_default().to_ascii_lowercase();
        if path.is_dir() {
            find(&path, files);
        } else if ["mov", "jpg", "jpeg", "png"].iter().any(|one| end == *one) {
            files.push(path);
        }
    }
}

fn look(file: &Path) -> Result<String, String> {
    let mut film = Film::open(file, WHOLE)?;
    let facts = film.facts();
    let mut picture = Picture::default();
    for number in [0, facts.count as u64 / 2] {
        let read = film.read(number, &mut picture);
        read.map_err(|e| format!("{}: picture {number}: {e}", file.display()))?;
    }
    let rate = f64::from(facts.count as u32) / facts.seconds;
    let [width, height] = facts.size;
    Ok(format!(
        "{:?} {width} x {height}, {rate:.2} a second",
        facts.kind
    ))
}
