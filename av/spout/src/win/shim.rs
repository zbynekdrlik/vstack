//! The calls into the library of Spout, one at a time.

use super::list::senders;
use super::lock::{give_back, give_back_all};
use crate::lock::all_of;
use crate::names::lock_of;
use crate::state::{Facts, Listed};
use crate::SpoutError;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Query, ID3D11Texture2D};

type Raw = *mut c_void;

// `shim.cpp`. It lets no exception out.
unsafe extern "C" {
    fn spout_out_open(device: Raw, name: *const c_char) -> Raw;
    fn spout_out_listed(sender: Raw) -> c_int;
    fn spout_out_take_name(sender: Raw) -> c_int;
    fn spout_out_send(sender: Raw, texture: Raw, copied: Raw, limit_ms: u64) -> c_int;
    fn spout_out_facts(sender: Raw, made: *mut bool, same_name: *mut bool);
    fn spout_out_list_again(sender: Raw) -> c_int;
    fn spout_out_give_up(sender: Raw) -> c_int;
    fn spout_out_close(sender: Raw);
}

/// The library writes into memory of the whole program at any call, so only one thread is in it.
fn alone<T>(call: impl FnOnce() -> T) -> T {
    static LIBRARY: Mutex<()> = Mutex::new(());
    let _alone = LIBRARY.lock().unwrap_or_else(PoisonError::into_inner);
    call()
}

/// For a call that looks for the senders of dead programs. It takes the locks of all entries, and
/// a sender whose lock was left behind is dropped from the list, so that it is only there before.
fn among_all<T>(call: impl FnOnce() -> T) -> T {
    // The list of a dead program is given back by the first try, and the second one reads it.
    let all = || senders().or_else(|_| senders()).unwrap_or_default();
    let mut names = all();
    let result = call();
    names.extend(all());
    give_back_all(names.iter().map(|name| lock_of(name)));
    result
}

/// The sender of the library. Its thread has no lock of Spout after a call ([`crate::lock`]).
pub(super) struct Shim {
    raw: NonNull<c_void>,
    locks: [String; 4],
}

impl Shim {
    /// `spelled` is `name` for the library. The device has to live longer than this.
    pub fn open(device: &ID3D11Device, spelled: &CStr, name: &str) -> Result<Shim, SpoutError> {
        let locks = all_of(name);
        let raw = alone(|| {
            // SAFETY: a living device and a text that ends with a zero.
            let raw = among_all(|| unsafe { spout_out_open(device.as_raw(), spelled.as_ptr()) });
            give_back_all(locks.iter().cloned());
            raw
        });
        let call = "OpenDirectX11";
        let raw = NonNull::new(raw).ok_or(SpoutError::Nothing { call })?;
        Ok(Shim { raw, locks })
    }

    fn call<T>(&self, call: impl FnOnce(Raw) -> T) -> T {
        alone(|| {
            let result = call(self.raw.as_ptr());
            for lock in &self.locks {
                give_back(lock);
            }
            result
        })
    }

    pub fn listed(&self) -> Listed {
        // SAFETY: the sender lives, here and below.
        Listed::from_code(self.call(|sender| unsafe { spout_out_listed(sender) }))
    }

    pub fn take_name(&self) -> i32 {
        self.call(|sender| among_all(|| unsafe { spout_out_take_name(sender) }))
    }

    pub fn send(&self, texture: &ID3D11Texture2D, copied: &ID3D11Query, limit_ms: u64) -> i32 {
        let (texture, copied) = (texture.as_raw(), copied.as_raw());
        self.call(|sender| unsafe { spout_out_send(sender, texture, copied, limit_ms) })
    }

    pub fn facts(&self) -> Facts {
        let (mut made, mut same_name) = (false, false);
        self.call(|sender| unsafe { spout_out_facts(sender, &mut made, &mut same_name) });
        Facts {
            made,
            same_name,
            listed: self.listed(),
        }
    }

    pub fn list_again(&self) -> i32 {
        self.call(|sender| unsafe { spout_out_list_again(sender) })
    }

    pub fn give_up(&self) -> i32 {
        self.call(|sender| unsafe { spout_out_give_up(sender) })
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        // SAFETY: nobody uses it any more.
        self.call(|sender| unsafe { spout_out_close(sender) });
    }
}
