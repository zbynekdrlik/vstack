---
paths:
  - "av/film/**"
---

# Films and photos (av/film, crate `film-source`, vstack#223)

What it does and how to use it is in the crate's documentation (`av/film/src/lib.rs`). Here is what the code
does not show.

- **It plays on songs-snv during services** (wall-songs since December 2026, as `ws-loops`). `Player::go` is
  called by the thread that draws: nothing in it may wait for the disk or for the thread that reads.
- **A picture that cannot be read waits for its time like any other.** Given back at once, the thread ran ahead
  of the film as long as the file was away, and the film stood for minutes after (review of vstack#223).
- **No film of anybody is in the repository.** The films are bought, and this repository is public. The tests
  write their own (`write`, and the packer in `tests.rs` that uses every step of the codec). Real files are
  tried where they lie: `cargo run --release -p film-source --example scan -- FOLDER` opens all of them,
  `--example pace -- FILE...` says how long a picture takes.
- **"High Quality" of DXV3 (`YCG6`, `YG10`) is refused on purpose, not forgotten:** nobody had such a file. Its
  blocks are BC4 and BC5 in YCoCg, so the card's side has to change as well, in every program that draws.
- **Edition 2024**, unlike the workspace: `cargo fmt --all` knows it from the manifest.
