//! How long the pictures of loops take: `pace FILE...` reads up to 300 of each. With `--raw OUT`
//! the first file's pictures are written as they go to the graphics card.

use film_source::{Film, Picture};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

/// Larger than every photo, so each comes with all its points.
const WHOLE: [u32; 2] = [u32::MAX; 2];

fn main() -> Result<(), String> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut raw = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--raw" {
            raw = args.next();
        } else {
            files.push(arg.into());
        }
    }
    for path in files {
        let mut film = match Film::open(&path, WHOLE) {
            Ok(film) => film,
            Err(e) => {
                println!("FAILED {e}");
                continue;
            }
        };
        let mut out = match raw.take() {
            Some(out) => Some(std::fs::File::create(out).map_err(|e| e.to_string())?),
            None => None,
        };
        let mut picture = Picture::default();
        let mut times = Vec::new();
        let facts = film.facts();
        for number in 0..facts.count.min(300) as u64 {
            let start = Instant::now();
            if let Err(e) = film.read(number, &mut picture) {
                println!("FAILED {}: {e}", path.display());
                break;
            }
            times.push(start.elapsed().as_secs_f64() * 1e3);
            if let Some(out) = &mut out {
                for word in &picture.words {
                    out.write_all(&word.to_le_bytes())
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        times.sort_by(f64::total_cmp);
        let at = |part: f64| times.get((times.len() as f64 * part) as usize).copied();
        let [middle, worst] = [0.5, 0.99].map(|part| at(part).unwrap_or(f64::NAN));
        let rate = facts.count as f64 / facts.seconds;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        println!(
            "{:?} {:?} {:5} pictures {rate:6.2}/s  p50 {middle:5.2} ms  p99 {worst:5.2} ms  {name}",
            facts.size, facts.kind, facts.count
        );
    }
    Ok(())
}
