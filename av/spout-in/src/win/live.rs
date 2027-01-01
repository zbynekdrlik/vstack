//! The pictures of a sender as textures of wgpu, without a way through memory.
//!
//! Spout shares a texture of Direct3D 11 by a handle that Direct3D 12 cannot open. So there is a
//! device of Direct3D 11 on the same graphics card. It copies each new picture into one of a few
//! textures that both of them have open, and a fence tells when the copy is done. Which texture is
//! written and which one is shown is decided in [`crate::slots`].

use super::reader::{Probe, Reader};
use crate::refusal::Refusal;
use crate::slots::{self, Slot};
use spout_names::Entry;
use std::ffi::CString;
use std::time::{Duration, Instant};
use tracing::{info, warn};
use wgpu::hal::api::Dx12;
use windows::Win32::Foundation::{HANDLE, HMODULE, LUID, WAIT_FAILED};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter1,
    IDXGIFactory4, IDXGIResource1,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, Owned, PCWSTR};

/// One is shown, one is written, and one is free when the card is late with either.
const TEXTURES: usize = 4;
/// How long a look may wait for the sender's lock.
const LOCK_MS: u32 = 2;
/// How long the sender's lock is kept for a copy that the card does not finish. Senders wait 67 ms for
/// it before they leave a picture out.
const COPY_MS: u64 = 50;

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    /// The device of wgpu is not one of Direct3D 12.
    #[error("pictures of Spout need wgpu on Direct3D 12")]
    NotDirect3D12,
    #[error("no sender can have the name {0:?}, it has a zero in it")]
    Name(String),
    /// The sender's picture is there but cannot be opened on this graphics card.
    #[error(
        "the picture of {sender:?} cannot be opened on {card}; \
         its program most likely draws on another graphics card ({why})"
    )]
    Closed {
        sender: String,
        card: String,
        why: windows::core::Error,
    },
    /// The points of the picture are written in a way that is not known here.
    #[error("{sender:?} sends points of DXGI format {format}")]
    Format { sender: String, format: u32 },
    #[error("{0}: {1}")]
    Windows(&'static str, windows::core::Error),
}

fn failed(call: &'static str) -> impl Fn(windows::core::Error) -> LiveError {
    move |why| LiveError::Windows(call, why)
}

/// What a look at the sender found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// There is no such sender now. Its last picture stays.
    Nothing,
    /// The same picture as before.
    Same,
    /// A new picture is being copied; [`Live::newest`] gives it in a moment.
    New,
    /// The sender, or the card, is at work. Ask again shortly.
    Waiting,
}

/// A texture that both have open.
struct Shared {
    written: ID3D11Texture2D,
    drawn: wgpu::Texture,
    picture: u64,
    /// The last work that draws from it.
    used: Option<wgpu::SubmissionIndex>,
}

/// Waits until the card has done what it was given.
struct Copied {
    fence: ID3D11Fence,
    waits: u64,
    event: Owned<HANDLE>,
}

impl Copied {
    fn new(fence: ID3D11Fence) -> Result<Copied, LiveError> {
        // SAFETY: a plain call, and what it makes is only here.
        let event = unsafe {
            let event = CreateEventW(None, false, false, PCWSTR::null());
            Owned::new(event.map_err(failed("CreateEventW"))?)
        };
        Ok(Copied {
            fence,
            waits: 0,
            event,
        })
    }

    /// `false` when it is not done after [`COPY_MS`].
    fn wait(&mut self, context: &ID3D11DeviceContext4) -> windows::core::Result<bool> {
        self.waits += 1;
        let until = Instant::now() + Duration::from_millis(COPY_MS);
        // SAFETY: the fence is of the same device as the context, and the event is open.
        unsafe {
            context.Signal(&self.fence, self.waits)?;
            context.Flush();
            self.fence.SetEventOnCompletion(self.waits, *self.event)?;
            // The event can still be from a wait that was given up, so the fence has the last word.
            while self.fence.GetCompletedValue() < self.waits {
                let left = until.saturating_duration_since(Instant::now());
                // Rounded up: a wait of 0 ms would be no wait.
                let left = left.as_micros().div_ceil(1000) as u32;
                if left == 0 || WaitForSingleObject(*self.event, left) == WAIT_FAILED {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn fence(device: &ID3D11Device5) -> Result<ID3D11Fence, LiveError> {
    let mut fence: Option<ID3D11Fence> = None;
    // SAFETY: `fence` lives as long as the call.
    unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence) }
        .map_err(failed("CreateFence"))?;
    Ok(fence.expect("CreateFence gave it"))
}

/// Follows one sender by its name, through its ends, returns and changes of size.
pub struct Live {
    name: String,
    /// The same for Windows.
    spelled: CString,
    /// The name of the graphics card.
    card: String,
    device: wgpu::Device,
    ours: ID3D11Device,
    context: ID3D11DeviceContext4,
    reader: Reader,
    /// The size and the format that `shared` has.
    kind: Option<(u32, u32, DXGI_FORMAT)>,
    shared: Vec<Shared>,
    /// Counts the pictures: it has the number of the last one that the card has written.
    written: ID3D11Fence,
    pictures: u64,
    copied: Copied,
    /// The texture that `newest` gave, and where it is in `shared`.
    last: Option<wgpu::Texture>,
    given: Option<usize>,
    refusal: Refusal,
    /// Its entry could not be read the last time, and the log has it.
    is_odd: bool,
}

impl Live {
    /// Opens Direct3D 11 on the graphics card of `device`, which has to be driven through
    /// Direct3D 12. The sender need not be there yet.
    pub fn follow(device: &wgpu::Device, name: &str) -> Result<Live, LiveError> {
        let spelled = CString::new(name).map_err(|_| LiveError::Name(name.into()))?;
        let (ours, context, card) = direct3d_11(raw(device)?)?;
        let context = context
            .cast()
            .map_err(failed("ID3D11DeviceContext4 of Direct3D 11.4"))?;
        let fences: ID3D11Device5 = ours.cast().map_err(failed("ID3D11Device5"))?;
        Ok(Live {
            name: name.into(),
            spelled,
            card,
            device: device.clone(),
            reader: Reader::new(&ours, name).map_err(failed("the look at a picture"))?,
            ours,
            context,
            kind: None,
            shared: Vec::new(),
            written: fence(&fences)?,
            pictures: 0,
            copied: Copied::new(fence(&fences)?)?,
            last: None,
            given: None,
            refusal: Refusal::default(),
            is_odd: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Asks the sender once, and takes its picture when it is a new one. It waits at most 2 ms for
    /// the sender, and then until the card has copied its picture, because the sender would write
    /// into it meanwhile. That depends on what else the card does, so call it where a few
    /// milliseconds do no harm. After an error it can be asked again.
    pub fn look(&mut self) -> Result<Seen, LiveError> {
        // One that has not made its picture yet says only zeros.
        let entry = self.entry();
        let Some(entry) = entry.filter(|of| of.handle != 0 && of.width != 0 && of.height != 0)
        else {
            self.reader.close();
            return Ok(Seen::Nothing);
        };
        if self.reader.handle() != Some(entry.handle) && !self.open(entry.handle)? {
            return Ok(Seen::Waiting);
        }
        // SAFETY: a plain question to a living object.
        let done = unsafe { self.written.GetCompletedValue() };
        let Some(at) = slots::free(&self.states(), done) else {
            return Ok(Seen::Waiting);
        };
        let to = &self.shared[at].written;
        let copied = || self.copied.wait(&self.context);
        let probe = self.reader.poll(&self.context, LOCK_MS, to, copied);
        match probe.map_err(failed("a look at the picture"))? {
            Probe::Same => Ok(Seen::Same),
            Probe::Busy | Probe::Locked => Ok(Seen::Waiting),
            Probe::New => {
                let picture = self.pictures + 1;
                // SAFETY: the fence is of the same device.
                unsafe {
                    let signal = self.context.Signal(&self.written, picture);
                    signal.map_err(failed("Signal"))?;
                    self.context.Flush();
                }
                self.pictures = picture;
                self.shared[at].picture = picture;
                self.shared[at].used = None;
                Ok(Seen::New)
            }
        }
    }

    /// The newest picture that is there completely, also when the sender is gone. It is good until
    /// the next call of `newest`. Who draws from it says so with [`Live::used`].
    pub fn newest(&mut self) -> Option<wgpu::Texture> {
        // SAFETY: a plain question to a living object.
        let done = unsafe { self.written.GetCompletedValue() };
        if let Some(at) = slots::newest(&self.states(), done) {
            self.last = Some(self.shared[at].drawn.clone());
            self.given = Some(at);
        }
        self.last.clone()
    }

    /// The picture that `newest` gave last is drawn by this work. Until it is finished nothing is
    /// written into that texture.
    pub fn used(&mut self, by: wgpu::SubmissionIndex) {
        if let Some(at) = self.given {
            self.shared[at].used = Some(by);
        }
    }

    /// What Spout says about the sender. An entry that cannot be read is none: something else has the
    /// name, or this program may not see the sender's.
    fn entry(&mut self) -> Option<Entry> {
        let entry = spout_names::glance(&self.spelled);
        if let Err(why) = &entry
            && !self.is_odd
        {
            warn!(name = self.name, %why, "this sender of Spout is taken for none");
        }
        self.is_odd = entry.is_err();
        entry.ok().flatten()
    }

    fn states(&self) -> Vec<Slot> {
        let is_done = |work: &wgpu::SubmissionIndex| {
            let wait = wgpu::PollType::Wait {
                submission_index: Some(work.clone()),
                timeout: Some(Duration::ZERO),
            };
            self.device.poll(wait).is_ok()
        };
        let state = |one: &Shared| Slot {
            picture: one.picture,
            in_use: one.used.as_ref().is_some_and(|work| !is_done(work)),
        };
        self.shared.iter().map(state).collect()
    }

    /// Opens the sender's texture. `false` when the same one was refused and is not tried yet.
    fn open(&mut self, handle: u32) -> Result<bool, LiveError> {
        if !self.refusal.is_over(handle, Instant::now()) {
            return Ok(false);
        }
        // Until it is open.
        self.refusal.again(handle, Instant::now());
        self.reader.open(handle).map_err(|why| LiveError::Closed {
            sender: self.name.clone(),
            card: self.card.clone(),
            why,
        })?;
        let made = self.make_room();
        if made.is_err() {
            self.reader.close();
            return made.map(|_| false);
        }
        self.refusal.end();
        let size = self.kind.map(|(width, height, _)| [width, height]);
        info!(name = self.name, ?size, "a sender of Spout is open");
        Ok(true)
    }

    /// Textures like the sender's, unless they are there.
    fn make_room(&mut self) -> Result<(), LiveError> {
        let Some(of) = self.reader.desc() else {
            return Ok(());
        };
        let (width, height, format) = (of.Width, of.Height, of.Format);
        let of_wgpu = same_points(format).ok_or_else(|| LiveError::Format {
            sender: self.name.clone(),
            format: format.0 as u32,
        })?;
        let kind = (width, height, format);
        if self.kind == Some(kind) {
            return Ok(());
        }
        let one = |_| self.texture([width, height], format, of_wgpu);
        let shared = (0..TEXTURES).map(one).collect::<Result<_, _>>()?;
        // `last` keeps the picture of the old size until there is one of the new.
        (self.shared, self.given, self.kind) = (shared, None, Some(kind));
        Ok(())
    }

    /// Made by Direct3D 11, opened by Direct3D 12, and given to wgpu.
    fn texture(
        &self,
        [width, height]: [u32; 2],
        format: DXGI_FORMAT,
        of_wgpu: wgpu::TextureFormat,
    ) -> Result<Shared, LiveError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
        };
        let mut written: Option<ID3D11Texture2D> = None;
        // SAFETY: both live as long as the call.
        unsafe { self.ours.CreateTexture2D(&desc, None, Some(&mut written)) }
            .map_err(failed("CreateTexture2D"))?;
        let written = written.expect("CreateTexture2D gave it");
        let shared: IDXGIResource1 = written.cast().map_err(failed("IDXGIResource1"))?;
        let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
        // SAFETY: a plain call of a living object, and what it makes is only here. What is opened with
        // it does not need it any more.
        let handle = unsafe {
            let handle = shared.CreateSharedHandle(None, access, PCWSTR::null());
            Owned::new(handle.map_err(failed("CreateSharedHandle"))?)
        };
        let opened = self.opened(&handle)?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let dimension = wgpu::TextureDimension::D2;
        // SAFETY: it was made with this size and format just now.
        let texture = unsafe {
            wgpu::hal::dx12::Device::texture_from_raw(opened, of_wgpu, dimension, size, 1, 1, None)
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("a picture of Spout"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension,
            format: of_wgpu,
            // Only to draw from. Direct3D 12 then puts it back into the state that Direct3D 11 needs
            // after every work by itself, and wgpu never puts it into another one.
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        let state = wgpu::TextureUses::RESOURCE;
        // SAFETY: the texture was opened on this device and is as `desc` says. Nobody gets it
        // before a picture is in it, so wgpu need not empty it.
        let drawn = unsafe {
            self.device
                .create_texture_from_hal::<Dx12>(texture, &desc, state, true)
        };
        Ok(Shared {
            written,
            drawn,
            picture: 0,
            used: None,
        })
    }

    fn opened(&self, handle: &Owned<HANDLE>) -> Result<ID3D12Resource, LiveError> {
        let mut opened = None;
        // SAFETY: the handle is open, and `opened` lives as long as the call.
        unsafe { raw(&self.device)?.OpenSharedHandle(**handle, &mut opened) }
            .map_err(failed("OpenSharedHandle"))?;
        Ok(opened.expect("OpenSharedHandle gave it"))
    }
}

/// The device of Direct3D 12 under that of wgpu.
fn raw(device: &wgpu::Device) -> Result<ID3D12Device, LiveError> {
    // SAFETY: only another reference to it is taken, nothing is destroyed.
    let hal = unsafe { device.as_hal::<Dx12>() }.ok_or(LiveError::NotDirect3D12)?;
    Ok(hal.raw_device().clone())
}

/// Direct3D 11 on the same graphics card, and the name of the card.
fn direct3d_11(of: ID3D12Device) -> Result<(ID3D11Device, ID3D11DeviceContext, String), LiveError> {
    // SAFETY: plain questions to living objects; what the calls write to lives as long as they do.
    unsafe {
        let luid: LUID = of.GetAdapterLuid();
        let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(failed("CreateDXGIFactory1"))?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(luid)
            .map_err(failed("EnumAdapterByLuid"))?;
        let desc = adapter.GetDesc1().map_err(failed("GetDesc1"))?;
        let name = String::from_utf16_lossy(&desc.Description);
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(failed("D3D11CreateDevice"))?;
        Ok((
            device.expect("D3D11CreateDevice gave it"),
            context.expect("D3D11CreateDevice gave it"),
            name.trim_end_matches('\0').to_owned(),
        ))
    }
}

/// The format of wgpu for the sender's points.
fn same_points(format: DXGI_FORMAT) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as Wgpu;
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM => Some(Wgpu::Bgra8Unorm),
        DXGI_FORMAT_R8G8B8A8_UNORM => Some(Wgpu::Rgba8Unorm),
        DXGI_FORMAT_R10G10B10A2_UNORM => Some(Wgpu::Rgb10a2Unorm),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(Wgpu::Rgba16Float),
        _ => None,
    }
}
