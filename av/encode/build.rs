//! Compiles the shader to SPIR-V. It needs no outside tool, and a broken shader fails the build.

use std::error::Error;

#[cfg(feature = "vulkan")]
fn main() -> Result<(), Box<dyn Error>> {
    use naga::back::spv;
    use naga::valid::{Capabilities, ValidationFlags, Validator};

    const SHADER: &str = "src/vulkan/map.wgsl";
    println!("cargo::rerun-if-changed={SHADER}");
    let source = std::fs::read_to_string(SHADER)?;
    let module = naga::front::wgsl::parse_str(&source).map_err(|e| e.emit_to_string(&source))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
        .validate(&module)
        .map_err(|e| e.emit_to_string(&source))?;
    let options = spv::Options {
        // of Vulkan 1.1
        lang_version: (1, 3),
        // what every card has
        capabilities: Some([spv::Capability::Shader].into_iter().collect()),
        ..spv::Options::default()
    };
    let words = spv::write_vec(&module, &info, &options, None)?;
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?);
    std::fs::write(out.join("map.spv"), bytes)?;
    Ok(())
}

/// Without the encoder there is no shader.
#[cfg(not(feature = "vulkan"))]
fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    Ok(())
}
