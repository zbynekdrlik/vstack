//! Compiles the shader to SPIR-V. It needs no outside tool, and a broken shader fails the build.

use std::error::Error;
use std::path::PathBuf;
use std::{env, fs};

use naga::back::spv;
use naga::valid::{Capabilities, ValidationFlags, Validator};

const SHADER: &str = "src/scale.wgsl";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed={SHADER}");
    let source = fs::read_to_string(SHADER)?;
    let module = naga::front::wgsl::parse_str(&source).map_err(|e| e.emit_to_string(&source))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
        .validate(&module)
        .map_err(|e| e.emit_to_string(&source))?;
    // `card-compute` turns on the last one; every card of Vulkan 1.3 has the others.
    let used = [
        spv::Capability::Shader,
        spv::Capability::ImageQuery,
        spv::Capability::StorageImageExtendedFormats,
    ];
    let options = spv::Options {
        lang_version: (1, 3),
        capabilities: Some(used.into_iter().collect()),
        ..spv::Options::default()
    };
    let words = spv::write_vec(&module, &info, &options, None)?;
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    fs::write(PathBuf::from(env::var("OUT_DIR")?).join("scale.spv"), bytes)?;
    Ok(())
}
