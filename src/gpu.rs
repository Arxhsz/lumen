//! Recording through the graphics card. Windows hands over each frame as a
//! texture and the card's video encoder takes it from there, so no picture is
//! ever copied through ordinary memory or converted by the processor.
use windows::core::{factory, Interface, Result};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::record::{Recorder, Video};

pub struct Gpu {
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    latest: ID3D11Texture2D, // the newest picture of the screen
    samples: IMFVideoSampleAllocatorEx,
    video: Video,
    area: D3D11_BOX,
    seen: bool,
    fresh: u32,
}

fn missing() -> windows::core::Error {
    E_FAIL.into()
}

/// The graphics card with the most memory of its own, which skips virtual
/// adapters such as USB display drivers.
fn best_adapter() -> Result<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut best: Option<(usize, IDXGIAdapter1)> = None;
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            let memory = adapter.GetDesc1()?.DedicatedVideoMemory;
            if best.as_ref().is_none_or(|(most, _)| memory > *most) {
                best = Some((memory, adapter));
            }
            index += 1;
        }
        best.map(|(_, adapter)| adapter).ok_or_else(missing)
    }
}

impl Gpu {
    pub fn new(monitor: HMONITOR, path: &str, width: u32, height: u32, fps: u32, mbps: u32, hevc: bool, sound: bool) -> Result<Gpu> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &best_adapter()?, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context),
            )?;
            let device: ID3D11Device = device.ok_or_else(missing)?;
            let context: ID3D11DeviceContext = context.ok_or_else(missing)?;
            // The capture and the encoder use the card from their own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?;
            let shared: IDirect3DDevice = inspectable.cast()?;
            let item: GraphicsCaptureItem =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForMonitor(monitor)?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &shared, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size()?,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            session.SetIsCursorCaptureEnabled(true)?;
            let _ = session.SetIsBorderRequired(false); // no yellow outline

            let mut latest = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut latest),
            )?;

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(missing)?;
            manager.ResetDevice(&device, token)?;
            let (video, input) = Video::create(path, width, height, fps, mbps, hevc, sound, Some(&manager))?;

            // A few textures that go round: one is reused once the encoder is done with it.
            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
            let samples = IMFVideoSampleAllocatorEx::from_raw(raw);
            samples.SetDirectXManager(&manager)?;
            let mut options = None;
            MFCreateAttributes(&mut options, 2)?;
            let options = options.ok_or_else(missing)?;
            options.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
            options.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            samples.InitializeSampleAllocatorEx(2, 8, &options, &input)?;

            session.StartCapture()?;
            Ok(Gpu {
                context,
                pool,
                session,
                latest: latest.ok_or_else(missing)?,
                samples,
                video,
                area: D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 },
                seen: false,
                fresh: 0,
            })
        }
    }
}

impl Recorder for Gpu {
    fn add(&mut self, time: i64, duration: i64) -> Result<bool> {
        unsafe {
            // Take the newest frame. Windows only sends one when something changed.
            let mut newest = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                newest = Some(frame);
            }
            if let Some(frame) = newest {
                let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                let texture: ID3D11Texture2D = access.GetInterface()?;
                self.context.CopySubresourceRegion(&self.latest, 0, 0, 0, 0, &texture, 0, Some(&self.area));
                frame.Close()?;
                self.seen = true;
                self.fresh += 1;
            }
            if !self.seen {
                return Ok(false);
            }
            // All textures still with the encoder: skip this frame rather than pile up memory.
            let Ok(sample) = self.samples.AllocateSample() else { return Ok(false) };
            let buffer = sample.GetBufferByIndex(0)?;
            let surface: IMFDXGIBuffer = buffer.cast()?;
            let mut raw = std::ptr::null_mut();
            surface.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let target = ID3D11Texture2D::from_raw(raw);
            self.context.CopySubresourceRegion(&target, surface.GetSubresourceIndex()?, 0, 0, 0, &self.latest, 0, None);
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.video.write(&sample)?;
            Ok(true)
        }
    }

    fn hear(&mut self, pcm: Vec<i16>, time: i64, duration: i64) -> Result<()> {
        self.video.hear(&pcm, time, duration)
    }

    fn finish(self: Box<Self>) -> Result<()> {
        let _ = self.session.Close();
        let _ = self.pool.Close();
        self.video.finish()
    }

    fn about(&self) -> String {
        format!("graphics card, {} new pictures", self.fresh)
    }
}
