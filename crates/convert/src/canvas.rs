//! A picture in memory for Direct2D to draw on, in software.
//!
//! The graphics card is left out on purpose. Its driver would be the largest thing in the whole
//! process, and some of them never let a process end that has shown a PDF.

use std::sync::Mutex;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;

struct Canvas {
    ctx: ID2D1DeviceContext5,
    device: IDXGIDevice,
}
/// Only used behind the lock below.
unsafe impl Send for Canvas {}

/// Kept for the next picture, since starting takes longer than most drawings.
static CANVAS: Mutex<Option<Canvas>> = Mutex::new(None);

impl Canvas {
    unsafe fn new() -> Result<Self> {
        let mut d3d = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
        let device: IDXGIDevice = d3d.ok_or(E_FAIL)?.cast()?;
        let ctx = D2D1CreateDevice(&device, None)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?.cast()?;
        Ok(Self { ctx, device })
    }

    unsafe fn draw(&self, w: u32, h: u32, paint: impl FnOnce(&ID2D1DeviceContext5, &IDXGIDevice) -> Result<()>) -> Result<Vec<u8>> {
        let size = D2D_SIZE_U { width: w, height: h };
        let bitmap = |options| {
            let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            self.ctx.CreateBitmap(size, None, 0, &D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() })
        };
        let target = bitmap(D2D1_BITMAP_OPTIONS_TARGET)?;
        self.ctx.SetTarget(&target);
        self.ctx.BeginDraw();
        self.ctx.Clear(None);
        let painted = paint(&self.ctx, &self.device);
        let ended = self.ctx.EndDraw(None, None);
        self.ctx.SetTarget(None);
        painted.and(ended)?;
        let copy = bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)?;
        copy.CopyFromBitmap(None, &target, None)?;
        let m = copy.Map(D2D1_MAP_OPTIONS_READ)?;
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h as usize {
            px.extend_from_slice(std::slice::from_raw_parts(m.bits.add(y * m.pitch as usize), w as usize * 4));
        }
        copy.Unmap()?;
        Ok(px)
    }
}

/// Blue, green, red and alpha from the top left, with the colours already multiplied by alpha.
pub fn draw(w: u32, h: u32, paint: impl FnOnce(&ID2D1DeviceContext5, &IDXGIDevice) -> Result<()>) -> Result<Vec<u8>> {
    let mut held = CANVAS.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let canvas = match held.take() {
            Some(c) => c,
            None => Canvas::new()?,
        };
        // One that failed isn't kept.
        let px = canvas.draw(w, h, paint)?;
        *held = Some(canvas);
        Ok(px)
    }
}
