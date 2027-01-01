//! Compiles shaders with the compiler that Windows brings.

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCOMPILE_OPTIMIZATION_LEVEL3;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Error, PCSTR, Result, s, w};

type D3DCompileFn = unsafe extern "system" fn(
    data: *const u8,
    size: usize,
    name: PCSTR,
    defines: *const D3D_SHADER_MACRO,
    include: *mut core::ffi::c_void,
    entry: PCSTR,
    target: PCSTR,
    flags1: u32,
    flags2: u32,
    code: *mut Option<ID3DBlob>,
    errors: *mut Option<ID3DBlob>,
) -> windows::core::HRESULT;

/// Loaded when somebody is followed, never linked: a program starts also without the DLL, which is a
/// part of Windows, and can say why there is no picture.
fn compiler() -> Result<D3DCompileFn> {
    // SAFETY: the library is a part of Windows and stays loaded, and its function has this form.
    unsafe {
        let dll = LoadLibraryExW(w!("d3dcompiler_47.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let f = GetProcAddress(dll, s!("D3DCompile")).ok_or_else(Error::from_thread)?;
        Ok(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            D3DCompileFn,
        >(f))
    }
}

/// The byte code of `entry` in `source` for `target` (`ps_4_0`, `cs_5_0`, …); the compiler's own
/// text on an error.
pub fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let f = compiler()?;
    let (mut code, mut errors) = (None, None);
    // SAFETY: the blob is as long as it says, and it lives until the copy is made.
    let bytes = |b: &ID3DBlob| unsafe {
        std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
    };
    // SAFETY: the names end with a zero, and the rest lives as long as the call.
    let r = unsafe {
        f(
            source.as_ptr(),
            source.len(),
            PCSTR::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            &mut errors,
        )
    };
    if let Err(e) = r.ok() {
        let text = errors.as_ref().map(bytes).unwrap_or_default();
        return Err(Error::new(e.code(), String::from_utf8_lossy(&text)));
    }
    code.as_ref().map(bytes).ok_or_else(|| Error::from(E_FAIL))
}
