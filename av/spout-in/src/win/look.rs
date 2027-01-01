//! One look at the sender's picture, taken on the card: a signature of 8 bytes that differs when the
//! picture does.
//!
//! The shader reads every point: a thin edge is all that changes when a small shape moves by one
//! point, and a sample of the points misses it. A sample would not save much either, its tiles still
//! have to be fetched from the memory of the card (wall-bridge#60).

use super::shader;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Error, Interface, Result, s};

/// Two sums over a hash of each point's colour, transparency and place, in steps of 8 bits. Two
/// pictures with the same ones count as one.
pub type Signature = [u32; 2];

/// Points along one side of a shader group: 8×8 threads of 8×8 points.
const GROUP: u32 = 64;
const BYTES: u32 = size_of::<Signature>() as u32;

/// `result` is the [`Signature`]. The sums are the same in whatever order the GPU works. A
/// thread adds up its 64 points, a group its 64 threads, and only then all groups together, so few
/// writes meet at the same address.
const SHADER: &str = "
Texture2D<float4> picture : register(t0);
RWByteAddressBuffer result : register(u0);
groupshared uint sum0, sum1;

uint mix(uint h) {
    h ^= h >> 16; h *= 0x85ebca6b;
    h ^= h >> 13; h *= 0xc2b2ae35;
    return h ^ (h >> 16);
}

[numthreads(8, 8, 1)]
void cs(uint3 id : SV_DispatchThreadID, uint index : SV_GroupIndex) {
    if (index == 0) {
        sum0 = 0; sum1 = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint2 size;
    picture.GetDimensions(size.x, size.y);
    uint2 sum = 0;
    for (uint i = 0; i < 64; i++) {
        uint2 at = id.xy * 8 + uint2(i & 7, i >> 3);
        if (any(at >= size)) continue;
        uint4 c = uint4(picture.Load(int3(at, 0)) * 255.0 + 0.5);
        uint value = c.r | (c.g << 8) | (c.b << 16) | (c.a << 24);
        uint place = at.x | (at.y << 16);
        sum += uint2(mix(value ^ (place * 0x9e3779b1)), mix(value * 0xcc9e2d51 + place * 0x1b873593));
    }
    InterlockedAdd(sum0, sum.x);
    InterlockedAdd(sum1, sum.y);
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        result.InterlockedAdd(0, sum0);
        result.InterlockedAdd(4, sum1);
    }
}
";

pub struct Looker {
    shader: ID3D11ComputeShader,
    result: ID3D11Buffer,
    result_view: ID3D11UnorderedAccessView,
    stage: ID3D11Buffer,
}

impl Looker {
    pub fn new(device: &ID3D11Device) -> Result<Looker> {
        let code = shader::compile(SHADER, s!("cs"), s!("cs_5_0"))?;
        let mut cs = None;
        // SAFETY: both live as long as the call, and the code comes from the compiler.
        unsafe { device.CreateComputeShader(&code, None, Some(&mut cs))? };
        let result = buffer(
            device,
            D3D11_BUFFER_DESC {
                ByteWidth: BYTES,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS.0 as u32,
                ..Default::default()
            },
        )?;
        let raw = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: BYTES / 4,
                    Flags: D3D11_BUFFER_UAV_FLAG_RAW.0 as u32,
                },
            },
        };
        let mut result_view = None;
        // SAFETY: all three live as long as the call.
        unsafe { device.CreateUnorderedAccessView(&result, Some(&raw), Some(&mut result_view))? };
        Ok(Looker {
            shader: cs.ok_or_else(|| Error::from(E_FAIL))?,
            result,
            result_view: result_view.ok_or_else(|| Error::from(E_FAIL))?,
            stage: buffer(
                device,
                D3D11_BUFFER_DESC {
                    ByteWidth: BYTES,
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                },
            )?,
        })
    }

    /// Queues a look at the picture of `size`; `answer` has it when the card is done. The caller
    /// flushes.
    pub fn ask(
        &self,
        ctx: &ID3D11DeviceContext,
        picture: &ID3D11ShaderResourceView,
        (width, height): (u32, u32),
    ) {
        // SAFETY: everything is of the same device, and `start` is as long as the buffer.
        unsafe {
            let start: Signature = [0; 2];
            ctx.UpdateSubresource(&self.result, 0, None, start.as_ptr().cast(), 0, 0);
            ctx.CSSetShader(&self.shader, None);
            ctx.CSSetShaderResources(0, Some(&[Some(picture.clone())]));
            let view = Some(self.result_view.clone());
            ctx.CSSetUnorderedAccessViews(0, 1, Some(&view), None);
            ctx.Dispatch(width.div_ceil(GROUP), height.div_ceil(GROUP), 1);
            // The next look first copies into the picture: it does not stay bound here.
            ctx.CSSetShaderResources(0, Some(&[None]));
            ctx.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
            ctx.CopyResource(&self.stage, &self.result);
        }
    }

    /// The signature of the last look. Never waits: `DXGI_ERROR_WAS_STILL_DRAWING` until the card
    /// is done.
    pub fn answer(&self, ctx: &ID3D11DeviceContext) -> Result<Signature> {
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: what is mapped is as long as a `Signature`, and it is read before it goes.
        unsafe {
            ctx.Map(
                &self.stage,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut m),
            )?;
            let signature = *(m.pData as *const Signature);
            ctx.Unmap(&self.stage, 0);
            Ok(signature)
        }
    }
}

fn buffer(device: &ID3D11Device, desc: D3D11_BUFFER_DESC) -> Result<ID3D11Buffer> {
    let mut b = None;
    // SAFETY: both live as long as the call.
    unsafe { device.CreateBuffer(&desc, None, Some(&mut b))? };
    b.ok_or_else(|| Error::from(E_FAIL))
}

/// To look at `t`.
pub fn view(device: &ID3D11Device, t: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
    let resource: ID3D11Resource = t.cast()?;
    let mut v = None;
    // SAFETY: both live as long as the call.
    unsafe { device.CreateShaderResourceView(&resource, None, Some(&mut v))? };
    v.ok_or_else(|| Error::from(E_FAIL))
}
