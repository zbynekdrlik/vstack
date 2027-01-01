//! The sender on Windows. What is decided is in the modules beside this one, here is only what
//! asks Windows and the library of Spout.

mod card;
mod list;
mod lock;
mod shim;
#[cfg(test)]
mod tests;

pub use list::{entry, senders};
pub use lock::{holder_of_the_list, End, Sentinel};

use crate::lock::Holder;
use crate::name::spelled;
use crate::state::{self, Listed, Registration, KEPT, NOT_MADE, UNREADABLE};
use crate::{picture, Picture, Sent, SpoutError};
use shim::Shim;
use spout_names::{lock_of, lock_of_the_picture, LIST};
use std::fmt;
use std::slice::from_raw_parts_mut;
use std::time::Instant;
use tracing::{info, warn};
use windows::core::{IUnknown, Interface};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D, D3D11_CPU_ACCESS_WRITE,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

/// The card copies a picture in less than a millisecond. One that needs this long has hung.
const LIMIT_MS: u64 = 2000;

/// An error of Windows in the words of this crate.
fn failed(call: &'static str) -> impl Fn(windows::core::Error) -> SpoutError {
    move |e| SpoutError::of_windows(call, e.code().0 as u32)
}

/// Shows its pictures to every program on this computer that receives over Spout. It is in the list
/// of senders from its first picture until it is dropped. It stays on the thread that made it.
pub struct Sender {
    // The first field, so that it goes before the device that it uses.
    shim: Shim,
    name: String,
    registration: Registration,
    /// Pictures in a row that did not get their lock.
    kept: u32,
    /// Pictures since it is in the list.
    pictures: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Says when the card has done a copy.
    copied: ID3D11Query,
    /// Pictures from memory are written here.
    page: Option<Page>,
}

/// A texture that the processor writes and the card reads.
struct Page {
    size: [u32; 2],
    texture: ID3D11Texture2D,
}

impl Sender {
    /// On the graphics card with the most memory. Resolume has to run on the same one.
    pub fn open(name: &str) -> Result<Sender, SpoutError> {
        let (device, card) = card::open()?;
        let sender = Sender::on(&device, name)?;
        info!(
            name,
            card, "a sender of Spout, others see it from its first picture"
        );
        Ok(sender)
    }

    /// For textures that a program has already on its own `device`. Nobody else may use the device's
    /// immediate context while the sender does, also not another sender on another thread.
    pub fn on(device: &ID3D11Device, name: &str) -> Result<Sender, SpoutError> {
        let spelled = spelled(name)?;
        // SAFETY: plain calls of a living device.
        let context =
            unsafe { device.GetImmediateContext() }.map_err(failed("GetImmediateContext"))?;
        let copied = query(device)?;
        let shim = Shim::open(device, &spelled, name)?;
        let is_taken = is_taken(&shim, name);
        state::claim(is_taken, name, || shim.take_name())?;
        Ok(Sender {
            shim,
            name: name.into(),
            registration: Registration::New,
            kept: 0,
            pictures: 0,
            device: device.clone(),
            context,
            copied,
            page: None,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn registration(&self) -> Registration {
        self.registration
    }

    /// Sends a picture from memory. It returns when the receivers have it.
    pub fn send(&mut self, picture: Picture<'_>) -> Result<Sent, SpoutError> {
        let start = Instant::now();
        let texture = self.write(picture)?;
        self.hand_over(&texture, start)
    }

    /// Sends a texture of the sender's own device, in one size, one layer and one sample a point. Its
    /// colour has to be multiplied by its alpha.
    pub fn send_texture(&mut self, texture: &ID3D11Texture2D) -> Result<Sent, SpoutError> {
        let start = Instant::now();
        let mut of = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: both live as long as the call.
        unsafe { texture.GetDesc(&mut of) };
        picture::one([of.MipLevels, of.ArraySize, of.SampleDesc.Count])?;
        // SAFETY: a plain question to a living object.
        let device = unsafe { texture.GetDevice() }.map_err(failed("GetDevice"))?;
        if !same(&device, &self.device)? {
            return Err(SpoutError::Picture("a texture of another device".into()));
        }
        self.hand_over(texture, start)
    }

    /// `start` is when somebody asked for it.
    fn hand_over(&mut self, texture: &ID3D11Texture2D, start: Instant) -> Result<Sent, SpoutError> {
        if let Err(why) = state::before(self.registration, || is_taken(&self.shim, &self.name)) {
            return Err(self.give_up(why));
        }
        let code = self.shim.send(texture, &self.copied, LIMIT_MS);
        let took = start.elapsed();
        let (left_out, code) = state::left_out(code);
        // SAFETY: a plain question to a living device.
        if let Err(e) = unsafe { self.device.GetDeviceRemovedReason() } {
            self.give_up("the graphics card was lost");
            return Err(SpoutError::CardLost {
                call: "GetDeviceRemovedReason",
                code: e.code().0 as u32,
            });
        }
        let was_listed = self.registration == Registration::Listed;
        match state::after(self.registration, code, || self.shim.facts()) {
            Ok(registration) => self.registration = registration,
            Err(why) => return Err(self.give_up(why)),
        }
        let held = || self.holder_of_the_picture().is_some();
        match state::kept(self.kept, left_out, held) {
            Ok(kept) => self.kept = kept,
            Err(why) => return Err(self.give_up(why)),
        }
        match code {
            state::NOT_COPIED => {
                // The card still reads this one, and whoever writes into it would wait for that.
                self.page = None;
                return Err(SpoutError::NotCopied(LIMIT_MS));
            }
            code => state::done(code, "SendTexture")?,
        }
        let listed_again = was_listed && self.list_again();
        Ok(Sent {
            took,
            listed: self.registration == Registration::Listed,
            left_out,
            listed_again,
        })
    }

    /// Writes the picture into the page, as Spout wants it.
    fn write(&mut self, picture: Picture<'_>) -> Result<ID3D11Texture2D, SpoutError> {
        let rows = picture.rows()?;
        let size = [picture.width, picture.height];
        let texture = match &self.page {
            Some(page) if page.size == size => page.texture.clone(),
            _ => {
                let texture = page(&self.device, size)?;
                self.page.insert(Page { size, texture }).texture.clone()
            }
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a texture of this device that the processor may write.
        unsafe {
            self.context
                .Map(&texture, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))
        }
        .map_err(failed("Map"))?;
        for (i, row) in rows.enumerate() {
            // SAFETY: until `Unmap` there are as many rows as the texture is high, `RowPitch` bytes
            // apart, and each has room for its points. `rows` gives no more and no longer ones.
            let to = unsafe {
                let start = mapped.pData.cast::<u8>().add(i * mapped.RowPitch as usize);
                from_raw_parts_mut(start, row.len())
            };
            picture::write(row, to);
        }
        // SAFETY: it was mapped just now, and nothing points into it any more.
        unsafe { self.context.Unmap(&texture, 0) };
        Ok(texture)
    }

    /// Puts the name back when another program dropped it from the list. When that does not work the
    /// next picture finds out why, as the first one does.
    fn list_again(&mut self) -> bool {
        self.pictures += 1;
        let held = || lock::holder(&lock_of(LIST)).is_some();
        if !state::is_dropped(self.pictures, held, || self.shim.listed()) {
            return false;
        }
        let done = state::done(self.shim.list_again(), "RegisterSenderName");
        // The library says yes also when the list is full.
        let is_back = done.is_ok() && self.shim.listed() == Listed::Yes;
        let name = &self.name;
        warn!(
            name,
            is_back, "another program dropped the sender from the list of Spout"
        );
        if !is_back {
            self.registration = Registration::Unsure(0);
        }
        is_back
    }

    fn holder_of_the_picture(&self) -> Option<Holder> {
        lock::holder(&lock_of_the_picture(&self.name))
    }

    /// The sender is of no use any more: what it entered goes away. Says who is in the way.
    fn give_up(&mut self, why: &'static str) -> SpoutError {
        let holder = match why {
            KEPT => self.holder_of_the_picture(),
            NOT_MADE => lock::holder(&lock_of(&self.name)),
            UNREADABLE => lock::holder(&lock_of(LIST)),
            _ => None,
        };
        let name = self.name.clone();
        if !matches!(self.registration, Registration::Refused(_)) {
            self.registration = Registration::Refused(why);
            if let Err(error) = state::done(self.shim.give_up(), "ReleaseSender") {
                warn!(name, %error, "the sender did not go");
            }
        }
        let holder = holder.map(|holder| holder.to_string());
        SpoutError::Refused { name, why, holder }
    }
}

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut f = f.debug_struct("Sender");
        f.field("name", &self.name);
        f.field("registration", &self.registration);
        f.finish_non_exhaustive()
    }
}

/// Two interfaces are of one object when this one of theirs is the same.
fn same(one: &ID3D11Device, other: &ID3D11Device) -> Result<bool, SpoutError> {
    let of = |device: &ID3D11Device| device.cast::<IUnknown>().map_err(failed("IUnknown"));
    Ok(of(one)?.as_raw() == of(other)?.as_raw())
}

fn is_taken(shim: &Shim, name: &str) -> bool {
    state::is_taken(shim.listed(), || list::has_entry(name))
}

fn query(device: &ID3D11Device) -> Result<ID3D11Query, SpoutError> {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: both live as long as the call.
    unsafe { device.CreateQuery(&desc, Some(&mut query)) }.map_err(failed("CreateQuery"))?;
    query.ok_or(SpoutError::Nothing {
        call: "CreateQuery",
    })
}

fn page(device: &ID3D11Device, [width, height]: [u32; 2]) -> Result<ID3D11Texture2D, SpoutError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        // The order that Resolume was tried with.
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let call = "CreateTexture2D";
    let mut texture = None;
    // SAFETY: both live as long as the call.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(failed(call))?;
    texture.ok_or(SpoutError::Nothing { call })
}
