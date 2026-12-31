//! Opens Direct3D 11 on the card that [`crate::card`] chooses.

use super::failed;
use crate::card::{largest, text, Card};
use crate::SpoutError;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_DESC1,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
};

fn card(desc: &DXGI_ADAPTER_DESC1) -> Card {
    Card {
        name: text(&desc.Description),
        vendor: desc.VendorId,
        device: desc.DeviceId,
        memory: desc.DedicatedVideoMemory as u64,
        software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
    }
}

/// All cards, in the order of Windows.
pub(super) fn all() -> Result<Vec<(IDXGIAdapter1, Card)>, SpoutError> {
    // SAFETY: a plain call.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(failed("CreateDXGIFactory1"))?;
    let mut cards = Vec::new();
    // SAFETY: plain questions to living objects.
    unsafe {
        loop {
            let adapter = match factory.EnumAdapters1(cards.len() as u32) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => return Ok(cards),
                Err(e) => return Err(failed("EnumAdapters1")(e)),
            };
            let desc = adapter.GetDesc1().map_err(failed("GetDesc1"))?;
            cards.push((adapter, card(&desc)));
        }
    }
}

/// The largest card, and its name.
pub(super) fn open() -> Result<(ID3D11Device, String), SpoutError> {
    let (adapters, mut cards): (Vec<_>, Vec<_>) = all()?.into_iter().unzip();
    let chosen = largest(&cards).ok_or(SpoutError::NoCard)?;
    let adapter = adapters[chosen].cast().map_err(failed("IDXGIAdapter"))?;
    let device = device(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN)?;
    Ok((device, cards.swap_remove(chosen).name))
}

/// Direct3D on this adapter, or on the kind of card.
pub(super) fn device(
    adapter: Option<&IDXGIAdapter>,
    kind: D3D_DRIVER_TYPE,
) -> Result<ID3D11Device, SpoutError> {
    let call = "D3D11CreateDevice";
    let mut device = None;
    // SAFETY: `device` lives as long as the call.
    unsafe {
        D3D11CreateDevice(
            adapter,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .map_err(failed(call))?;
    device.ok_or(SpoutError::Nothing { call })
}
