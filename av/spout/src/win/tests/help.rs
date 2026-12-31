//! The other side: a receiver, and other programs that send.

use super::super::{card, entry, senders};
use crate::names::{Entry, FIELD, LIST};
use crate::{picture, Picture};
use std::ffi::{c_void, CString};
use std::slice::{from_raw_parts, from_raw_parts_mut};
use windows::core::{s, PCSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_BC1_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::Memory::{
    CreateFileMappingA, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Registry::{RegGetValueA, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// So many senders fit into the list of Spout, when nobody set another number.
pub const FULL: usize = 64;

/// The turn of one test. The tests are programs of their own, so it is a lock of the system.
pub struct Turn {
    _lock: super::locks::Ours,
}

pub fn alone() -> Turn {
    let lock = super::locks::Ours::take("spout-out one test at a time", 300_000);
    let there = senders().unwrap();
    assert!(
        there.is_empty(),
        "somebody sends over Spout here: {there:?}"
    );
    Turn { _lock: lock }
}

/// A device on the software card.
pub fn warp() -> ID3D11Device {
    card::device(None, D3D_DRIVER_TYPE_WARP).unwrap()
}

/// A texture of the program, 64 × 64 points: so many sizes, layers and samples a point, with a picture
/// or empty.
pub fn texture(
    device: &ID3D11Device,
    format: DXGI_FORMAT,
    [sizes, layers, samples]: [u32; 3],
    picture: Option<&[u8]>,
) -> ID3D11Texture2D {
    let bind = match format {
        DXGI_FORMAT_BC1_UNORM => D3D11_BIND_SHADER_RESOURCE,
        _ => D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
    };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
        MipLevels: sizes,
        ArraySize: layers,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: samples,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = picture.map(|bytes| {
        assert_eq!(bytes.len(), 64 * 64 * 4);
        D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: 64 * 4,
            SysMemSlicePitch: 0,
        }
    });
    let mut texture = None;
    let data = data.as_ref().map(std::ptr::from_ref);
    // SAFETY: all live as long as the call, and the picture has as many bytes as the texture.
    unsafe { device.CreateTexture2D(&desc, data, Some(&mut texture)) }.unwrap();
    texture.unwrap()
}

/// How many times the name is in the list.
pub fn listed(name: &str) -> usize {
    senders().unwrap().iter().filter(|one| *one == name).count()
}

pub fn there(name: &str) -> Option<Entry> {
    entry(name).unwrap()
}

/// A picture for a test.
pub struct Rgba {
    width: u32,
    height: u32,
    pub bytes: Vec<u8>,
}

/// Bytes between two rows.
const BETWEEN: usize = 12;

impl Rgba {
    fn new(width: u32, height: u32, point: impl Fn(u32, u32) -> [u8; 4]) -> Rgba {
        let row = |y| {
            let points = (0..width).flat_map(move |x| [x, y]).collect::<Vec<_>>();
            let points = points.chunks(2).flat_map(|at| point(at[0], at[1]));
            points.chain([0xEE; BETWEEN]).collect::<Vec<u8>>()
        };
        Rgba {
            width,
            height,
            bytes: (0..height).flat_map(row).collect(),
        }
    }

    pub fn even(width: u32, height: u32, colour: [u8; 4]) -> Rgba {
        Rgba::new(width, height, |_, _| colour)
    }

    /// Every point is another one, and most are half transparent.
    pub fn waves(width: u32, height: u32, shift: u32) -> Rgba {
        Rgba::new(width, height, |x, y| {
            let wave = |of: u32| ((of + shift * 31) % 256) as u8;
            [wave(x * 3), wave(y * 7), wave(x + y * 5), wave(x * 11 + y)]
        })
    }

    fn stride(&self) -> usize {
        self.width as usize * 4 + BETWEEN
    }

    pub fn picture(&self) -> Picture<'_> {
        Picture {
            width: self.width,
            height: self.height,
            stride: self.stride(),
            rgba: &self.bytes,
        }
    }

    /// What has to arrive.
    pub fn premultiplied(&self) -> Vec<u8> {
        let mut all = Vec::new();
        for row in self.bytes.chunks(self.stride()) {
            let row = &row[..row.len() - BETWEEN];
            let mut out = vec![0; row.len()];
            picture::write(row, &mut out);
            all.extend(out);
        }
        all
    }
}

/// The texture with this handle in Spout.
pub fn shared(device: &ID3D11Device, handle: u32) -> windows::core::Result<ID3D11Texture2D> {
    let handle = HANDLE(handle as i32 as isize as *mut c_void);
    let mut texture = None;
    // SAFETY: a living device, and a handle that Windows looks up.
    unsafe { device.OpenSharedResource(handle, &mut texture) }?;
    Ok(texture.expect("Windows said yes"))
}

/// The picture of a sender, opened on a device of its own by what Spout says about it.
pub fn received(name: &str) -> Vec<u8> {
    let entry = there(name).expect("a sender");
    let device = warp();
    let desc = |texture: &ID3D11Texture2D| {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: both live.
        unsafe { texture.GetDesc(&mut desc) };
        desc
    };
    // SAFETY: plain calls of living objects; the mapped picture is read before `Unmap`, and it has
    // as many rows as the texture.
    unsafe {
        let shared = shared(&device, entry.handle).unwrap();
        let there = desc(&shared);
        assert_eq!((there.Width, there.Height), (entry.width, entry.height));
        let own = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..there
        };
        let mut copy = None;
        device.CreateTexture2D(&own, None, Some(&mut copy)).unwrap();
        let copy = copy.unwrap();
        let context = device.GetImmediateContext().unwrap();
        context.CopyResource(&copy, &shared);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .unwrap();
        let start = mapped.pData.cast::<u8>().cast_const();
        let row = |y| {
            let start = start.add(y * mapped.RowPitch as usize);
            from_raw_parts(start, entry.width as usize * 4).to_vec()
        };
        let all = (0..entry.height as usize).flat_map(row).collect();
        context.Unmap(&copy, 0);
        all
    }
}

/// Shared memory as another program makes it, or opens it when it is there.
struct Memory {
    file: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    size: usize,
}

impl Memory {
    fn new(name: &str, size: usize) -> Memory {
        let name = CString::new(name).unwrap();
        let name = PCSTR(name.as_ptr().cast());
        // SAFETY: the name lives as long as the call.
        unsafe {
            let (none, high, low) = (INVALID_HANDLE_VALUE, 0, size as u32);
            let file = CreateFileMappingA(none, None, PAGE_READWRITE, high, low, name).unwrap();
            let view = MapViewOfFile(file, FILE_MAP_ALL_ACCESS, 0, 0, size);
            assert!(!view.Value.is_null());
            Memory { file, view, size }
        }
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view has so many bytes until it is dropped.
        unsafe { from_raw_parts_mut(self.view.Value.cast(), self.size) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: both are open and only here.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.file);
        }
    }
}

fn write_list(list: &mut Memory, names: &[String]) {
    let bytes = list.bytes();
    bytes.fill(0);
    for (field, name) in bytes.chunks_mut(FIELD).zip(names) {
        field[..name.len()].copy_from_slice(name.as_bytes());
    }
}

/// As the library does it in another program that takes a sender for dead.
pub fn drop_from_the_list(name: &str) {
    let mut names = senders().unwrap();
    names.retain(|one| one != name);
    write_list(&mut Memory::new(LIST, FULL * FIELD), &names);
}

/// Senders of other programs: names in the list, each with an entry, so that the library keeps
/// them.
pub struct Fakes {
    list: Memory,
    _entries: Vec<Memory>,
    pub names: Vec<String>,
}

impl Fakes {
    pub fn new(count: usize) -> Fakes {
        assert!(matches!(longest_list(), None | Some(FULL)));
        let names: Vec<_> = (0..count)
            .map(|i| format!("spout-out test other {i:02}"))
            .collect();
        let entries = names.iter().map(|name| Memory::new(name, 4096)).collect();
        let mut fakes = Fakes {
            list: Memory::new(LIST, FULL * FIELD),
            _entries: entries,
            names,
        };
        fakes.write();
        fakes
    }

    /// Their names are the whole list now.
    pub fn write(&mut self) {
        write_list(&mut self.list, &self.names);
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        write_list(&mut self.list, &[]);
    }
}

/// The setting of Spout for the length of its list, when there is one.
fn longest_list() -> Option<usize> {
    let mut value = 0u32;
    let mut size = size_of_val(&value) as u32;
    let to = (&raw mut value).cast();
    let (key, name) = (s!("Software\\Leading Edge\\Spout"), s!("MaxSenders"));
    let (kind, out) = (RRF_RT_REG_DWORD, Some(&raw mut size));
    // SAFETY: `value` has room for a number of 32 bits.
    let result = unsafe { RegGetValueA(HKEY_CURRENT_USER, key, name, kind, None, Some(to), out) };
    match result {
        ERROR_SUCCESS => Some(value as usize),
        ERROR_FILE_NOT_FOUND => None,
        other => panic!("{other:?}"),
    }
}
