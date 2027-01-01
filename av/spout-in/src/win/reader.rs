//! Opens the texture that a sender shares, and takes a copy of each new picture in it.

use super::look::{self, Looker};
use crate::gate::LockGate;
use spout_names::lock_of_the_picture;
use std::ffi::CString;
use std::time::Instant;
use tracing::{info, warn};
use windows::Win32::Foundation::{E_FAIL, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::Win32::System::Threading::{
    CreateMutexExA, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::core::{Error, Owned, PCSTR, Result};

/// What one question found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Somebody else has the picture for longer than the question may wait.
    Locked,
    /// The card has not finished its look at the picture. Ask again shortly.
    Busy,
    Same,
    /// A new picture is being copied to where it was asked for.
    New,
}

struct Open {
    handle: u32,
    texture: ID3D11Texture2D,
    /// `None` when this program may not have it. Then the pictures are read as they are.
    lock: Option<Owned<HANDLE>>,
    /// What the look and the copy take. The sender can write the next picture while the card still looks
    /// at this one (wall-bridge#63).
    own: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    desc: D3D11_TEXTURE2D_DESC,
}

pub struct Reader {
    name: String,
    device: ID3D11Device,
    looker: Looker,
    open: Option<Open>,
    /// What the last new picture looked like.
    last: Option<look::Signature>,
    /// The card was asked for a look and has not answered.
    pending: bool,
    gate: LockGate,
    passes_over: bool,
    begin: Instant,
}

impl Reader {
    pub fn new(device: &ID3D11Device, name: &str) -> Result<Reader> {
        Ok(Reader {
            name: name.into(),
            device: device.clone(),
            looker: Looker::new(device)?,
            open: None,
            last: None,
            pending: false,
            gate: LockGate::default(),
            passes_over: false,
            begin: Instant::now(),
        })
    }

    /// Opens the texture with this handle in the place of the one before.
    pub fn open(&mut self, handle: u32) -> Result<()> {
        self.close();
        let mut texture: Option<ID3D11Texture2D> = None;
        // The library of Spout widens it like this.
        let shared = HANDLE(handle as i32 as isize as *mut _);
        // SAFETY: `texture` lives as long as the call. A handle that is none is an error.
        unsafe { self.device.OpenSharedResource(shared, &mut texture)? };
        let texture = texture.ok_or_else(|| Error::from(E_FAIL))?;
        let mut of = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: both live as long as the call.
        unsafe { texture.GetDesc(&mut of) };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: of.Width,
            Height: of.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: stored(of.Format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut own = None;
        // SAFETY: both live as long as the call.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut own))? };
        let own = own.ok_or_else(|| Error::from(E_FAIL))?;
        self.open = Some(Open {
            handle,
            view: look::view(&self.device, &own)?,
            own,
            texture,
            lock: self.lock_of_the_sender(),
            desc,
        });
        Ok(())
    }

    fn lock_of_the_sender(&self) -> Option<Owned<HANDLE>> {
        let lock = lock(&self.name);
        if let Err(why) = &lock {
            let name = &self.name;
            warn!(name, %why, "these pictures of Spout have no lock for us, half of one can be old");
        }
        lock.ok()
    }

    pub fn close(&mut self) {
        self.open = None;
        self.last = None;
        self.pending = false;
        self.gate = LockGate::default();
        self.passes_over = false;
    }

    /// The handle of the texture that is open.
    pub fn handle(&self) -> Option<u32> {
        self.open.as_ref().map(|open| open.handle)
    }

    /// Size and format of the pictures, when a texture is open. The format is never one with "sRGB".
    pub fn desc(&self) -> Option<&D3D11_TEXTURE2D_DESC> {
        self.open.as_ref().map(|open| &open.desc)
    }

    /// Asks once whether there is a new picture, and has it copied to `to`, a texture of the same size
    /// and format. It waits `wait_ms` at most for the sender.
    ///
    /// It never waits for the look of the card: that is asked for in one call and read in a later one.
    /// `copied` waits until the card has made the copy it was given, and only then the sender may write
    /// again: with the lock given back while the copy is only queued, half of the next picture would be
    /// in it when the card is late. `false` gives the copy up.
    pub fn poll(
        &mut self,
        context: &ID3D11DeviceContext,
        wait_ms: u32,
        to: &ID3D11Texture2D,
        copied: impl FnOnce() -> Result<bool>,
    ) -> Result<Probe> {
        if !self.pending {
            let Some(held) = self.lock(wait_ms) else {
                return Ok(Probe::Locked);
            };
            let Some(open) = &self.open else {
                return Ok(Probe::Same);
            };
            copy(context, &open.own, &open.texture);
            let size = (open.desc.Width, open.desc.Height);
            self.looker.ask(context, &open.view, size);
            // SAFETY: a plain call of a living object.
            unsafe { context.Flush() };
            let copied = copied();
            if held && let Some(lock) = &open.lock {
                // SAFETY: this thread has it.
                let _ = unsafe { ReleaseMutex(**lock) };
            }
            self.pending = copied?;
            if !self.pending {
                return Ok(Probe::Busy);
            }
        }
        let answer = self.looker.answer(context);
        if answer
            .as_ref()
            .is_err_and(|e| e.code() == DXGI_ERROR_WAS_STILL_DRAWING)
        {
            return Ok(Probe::Busy);
        }
        self.pending = false;
        let signature = answer?;
        let Some(open) = self.open.as_ref().filter(|_| self.last != Some(signature)) else {
            return Ok(Probe::Same);
        };
        copy(context, to, &open.own);
        // SAFETY: a plain call of a living object.
        unsafe { context.Flush() };
        self.last = Some(signature);
        Ok(Probe::New)
    }

    /// Whether the lock of the sender is ours now: `false` goes on without it, `None` tries again later.
    fn lock(&mut self, wait_ms: u32) -> Option<bool> {
        let Some(lock) = self.open.as_ref().and_then(|open| open.lock.as_ref()) else {
            return Some(false);
        };
        let now = self.begin.elapsed().as_millis() as u64;
        // SAFETY: the lock is open.
        let wait = unsafe { WaitForSingleObject(**lock, self.gate.wait_ms(wait_ms, now)) };
        let name = &self.name;
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            self.gate.on_locked();
            if std::mem::take(&mut self.passes_over) {
                info!(name, "the lock of these pictures of Spout is free again");
            }
            return Some(true);
        }
        self.gate.on_timeout(now);
        let passes_over = self.gate.bypass(now);
        if passes_over && !std::mem::replace(&mut self.passes_over, true) {
            warn!(
                name,
                "somebody keeps the lock of these pictures of Spout, they are read without it"
            );
        }
        passes_over.then_some(false)
    }
}

/// The format with the same numbers as they are stored. One with "sRGB" makes light of them for who
/// looks, and dark colours that differ look the same.
fn stored(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        format => format,
    }
}

/// Queues a copy of the whole picture.
fn copy(context: &ID3D11DeviceContext, to: &ID3D11Texture2D, from: &ID3D11Texture2D) {
    // SAFETY: both are of this device and have the same size, and formats of the same kind.
    unsafe { context.CopySubresourceRegion(to, 0, 0, 0, 0, from, 0, None) };
}

/// The lock of the sender's pictures. Sender and receiver both open it or make it, and its name is made
/// of bytes, as the library of Spout does it. Not more is asked for than to wait for it: that is
/// allowed also when the sender runs as administrator.
fn lock(sender: &str) -> Result<Owned<HANDLE>> {
    let name = CString::new(lock_of_the_picture(sender)).map_err(|_| Error::from(E_FAIL))?;
    // SAFETY: the name lives as long as the call, and what is opened is only here.
    unsafe {
        let name = PCSTR(name.as_ptr().cast());
        CreateMutexExA(None, name, 0, SYNCHRONIZATION_SYNCHRONIZE.0).map(|lock| Owned::new(lock))
    }
}
