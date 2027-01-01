//! A sender of Spout inside the test.

use spout_names::{Entry, FIELD, LIST, lock_of, lock_of_the_picture};
use std::ffi::CString;
use std::sync::mpsc;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HMODULE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::{CreateMutexA, ReleaseMutex, WaitForSingleObject};
use windows::core::{BOOL, Interface, PCSTR};

/// The software card that every Windows has.
pub fn device() -> (ID3D11Device, ID3D11DeviceContext) {
    let mut d = None;
    let mut c = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d),
            None,
            Some(&mut c),
        )
        .unwrap();
    }
    (d.unwrap(), c.unwrap())
}

pub fn texture(dev: &ID3D11Device, w: u32, h: u32, shared: bool) -> ID3D11Texture2D {
    texture_of(dev, w, h, shared, DXGI_FORMAT_B8G8R8A8_UNORM)
}

pub fn texture_of(
    dev: &ID3D11Device,
    w: u32,
    h: u32,
    shared: bool,
    format: DXGI_FORMAT,
) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: if shared {
            D3D11_RESOURCE_MISC_SHARED.0 as u32
        } else {
            0
        },
    };
    let mut t = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t)).unwrap() };
    t.unwrap()
}

pub fn fill(ctx: &ID3D11DeviceContext, tex: &ID3D11Texture2D, w: u32, h: u32, v: u8) {
    let data = vec![v; (w * h * 4) as usize];
    unsafe { ctx.UpdateSubresource(tex, 0, None, data.as_ptr() as _, w * 4, 0) };
    unsafe { ctx.Flush() };
}

/// Waits until the card has done all that it was given.
pub fn finish(dev: &ID3D11Device, ctx: &ID3D11DeviceContext) {
    let asked = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut done = None;
    unsafe {
        dev.CreateQuery(&asked, Some(&mut done)).unwrap();
        let done = done.unwrap();
        ctx.End(&done);
        let mut is_done = BOOL(0);
        while !is_done.as_bool() {
            let to = Some((&raw mut is_done).cast());
            ctx.GetData(&done, to, size_of::<BOOL>() as u32, 0).unwrap();
            std::thread::yield_now();
        }
    }
}

/// A named mapping kept alive for the test; filled with `bytes`.
struct Mapping(HANDLE);

fn mapping(name: &str, bytes: &[u8]) -> Mapping {
    let c = CString::new(name).unwrap();
    unsafe {
        let h = CreateFileMappingA(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            bytes.len() as u32,
            PCSTR(c.as_ptr() as _),
        )
        .unwrap();
        let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, bytes.len());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), v.Value as *mut u8, bytes.len());
        let _ = UnmapViewOfFile(v);
        Mapping(h)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The turn of one test. Each test can be a program of its own, so it is a lock of the system, and the
/// same one that the tests of `spout-out` take.
struct Turn(HANDLE);

fn alone() -> Turn {
    let lock = mutex("spout-out one test at a time");
    let got = unsafe { WaitForSingleObject(lock, 300_000) };
    assert!(got == WAIT_OBJECT_0 || got == WAIT_ABANDONED, "{got:?}");
    let turn = Turn(lock);
    let there = spout_names::senders().unwrap();
    assert!(
        there.is_empty(),
        "somebody sends over Spout here: {there:?}"
    );
    turn
}

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Named by its bytes, as the library of Spout does it.
fn mutex(name: &str) -> HANDLE {
    let name = CString::new(name).unwrap();
    unsafe { CreateMutexA(None, false, PCSTR(name.as_ptr().cast())).unwrap() }
}

/// Another thread has this lock as long as `meanwhile` runs.
fn keep(lock: HANDLE, meanwhile: impl FnOnce()) {
    let lock = lock.0 as usize;
    let (has, is_kept) = mpsc::channel();
    let (done, is_done) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let lock = HANDLE(lock as *mut _);
            let got = unsafe { WaitForSingleObject(lock, 10_000) };
            has.send(got == WAIT_OBJECT_0).unwrap();
            // Also when `meanwhile` panics.
            let _ = is_done.recv();
            unsafe { ReleaseMutex(lock).unwrap() };
        });
        assert!(is_kept.recv().unwrap());
        let _done = done;
        meanwhile();
    });
}

/// It is gone for everybody when it is dropped.
pub struct TestSender {
    _info: Mapping,
    _names: Mapping,
    mutex: HANDLE,
    /// That of its entry.
    of_the_entry: HANDLE,
    pub tex: ID3D11Texture2D,
    /// Last: given back when the mappings are gone.
    _turn: Turn,
}

pub fn sender(dev: &ID3D11Device, name: &str, w: u32, h: u32) -> TestSender {
    sender_of(dev, name, w, h, DXGI_FORMAT_B8G8R8A8_UNORM)
}

pub fn sender_of(
    dev: &ID3D11Device,
    name: &str,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
) -> TestSender {
    sender_with(name, texture_of(dev, w, h, true, format))
}

/// Sends what is in this texture, which has to be a shared one.
pub fn sender_with(name: &str, tex: ID3D11Texture2D) -> TestSender {
    let res: IDXGIResource = tex.cast().unwrap();
    let handle = unsafe { res.GetSharedHandle().unwrap() }.0 as usize as u32;
    let mut of = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut of) };
    let entry = Entry {
        handle,
        width: of.Width,
        height: of.Height,
        format: of.Format.0 as u32,
        program: String::new(),
    };
    TestSender::new(name, entry, tex)
}

impl TestSender {
    /// `entry` is what it says about its picture `tex`.
    pub fn new(name: &str, entry: Entry, tex: ID3D11Texture2D) -> TestSender {
        let turn = alone();
        let mut info = vec![0u8; 280];
        let numbers = [entry.handle, entry.width, entry.height, entry.format];
        for (to, number) in info.chunks_mut(4).zip(numbers) {
            to.copy_from_slice(&number.to_le_bytes());
        }
        let mut names = vec![0u8; FIELD * 4];
        names[..name.len()].copy_from_slice(name.as_bytes());
        TestSender {
            _info: mapping(name, &info),
            _names: mapping(LIST, &names),
            mutex: mutex(&lock_of_the_picture(name)),
            of_the_entry: mutex(&lock_of(name)),
            tex,
            _turn: turn,
        }
    }

    /// Somebody has the lock of the pictures as long as `meanwhile` runs.
    pub fn keep_the_lock(&self, meanwhile: impl FnOnce()) {
        keep(self.mutex, meanwhile);
    }

    /// The same with the lock of the entry, which the sender has while it writes its entry.
    pub fn keep_the_entry(&self, meanwhile: impl FnOnce()) {
        keep(self.of_the_entry, meanwhile);
    }

    /// Does `work` as the library of Spout writes a picture: nobody else reads meanwhile, and the
    /// card has finished it before the next one may.
    pub fn write(&self, dev: &ID3D11Device, ctx: &ID3D11DeviceContext, work: impl FnOnce()) {
        let got = unsafe { WaitForSingleObject(self.mutex, 10_000) };
        assert_eq!(got, WAIT_OBJECT_0);
        work();
        finish(dev, ctx);
        unsafe { ReleaseMutex(self.mutex).unwrap() };
    }
}

impl Drop for TestSender {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.mutex);
            let _ = CloseHandle(self.of_the_entry);
        }
    }
}
