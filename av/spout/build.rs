//! Builds the library of Spout (`vendor/spout2`, unchanged) and the few calls into it
//! (`src/win/shim.cpp`) when the target is Windows. Elsewhere there is no Spout and nothing to do.

/// Upstream's `SpoutDX_SOURCES`.
const SOURCES: [&str; 7] = [
    "SpoutDX.cpp",
    "SpoutCopy.cpp",
    "SpoutDirectX.cpp",
    "SpoutFrameCount.cpp",
    "SpoutSenderNames.cpp",
    "SpoutSharedMemory.cpp",
    "SpoutUtils.cpp",
];

/// What it calls of Windows. Its sources name most of them for the linker, but not `user32`.
const SYSTEM: [&str; 10] = [
    "d3d11", "dxgi", "user32", "gdi32", "advapi32", "shell32", "comctl32", "version", "winmm",
    "psapi",
];

const VENDOR: &str = "vendor/spout2";
const SHIM: &str = "src/win/shim.cpp";

/// As upstream builds its own static release: C++17, exceptions (which `cc` leaves out), and
/// names of one byte a letter. Only Microsoft's compiler takes these words.
fn cpp() -> cc::Build {
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .flag("-EHsc")
        .define("SPOUT_BUILD_STATIC", None)
        .define("NDEBUG", None)
        .include(VENDOR);
    build
}

fn main() {
    println!("cargo:rerun-if-changed={VENDOR}");
    println!("cargo:rerun-if-changed={SHIM}");
    let system = std::env::var("CARGO_CFG_TARGET_OS").expect("cargo says for which system");
    if system != "windows" {
        return;
    }
    // The compiler's warnings are shown only when a build fails, so they fail it.
    cpp()
        .warnings(true)
        .warnings_into_errors(true)
        .file(SHIM)
        .compile("spout_out_shim");
    let mut library = cpp();
    library.warnings(false).cargo_warnings(false);
    for source in SOURCES {
        library.file(format!("{VENDOR}/{source}"));
    }
    library.compile("spout_out_library");
    for name in SYSTEM {
        println!("cargo:rustc-link-lib=dylib={name}");
    }
}
