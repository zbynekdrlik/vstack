//! The shaders of the tests, here and in `av/encode/tests/card`.

use naga::back::spv;
use naga::valid::{Capabilities, ValidationFlags, Validator};

/// WGSL as the card wants it.
pub fn shader(source: &str) -> Vec<u8> {
    let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{e}"));
    let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
        .validate(&module)
        .unwrap_or_else(|e| panic!("{e:?}"));
    let used = [
        spv::Capability::Shader,
        spv::Capability::StorageImageExtendedFormats,
    ];
    let options = spv::Options {
        lang_version: (1, 3),
        capabilities: Some(used.into_iter().collect()),
        ..spv::Options::default()
    };
    let words = spv::write_vec(&module, &info, &options, None).unwrap();
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}
