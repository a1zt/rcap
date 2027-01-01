use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::Interface;

use crate::capture::d3d::D3dContext;
use crate::capture::{CaptureError, CapturedFrame, VideoCapturer};

pub struct WgcCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    canvas_tex: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    closed: Arc<AtomicBool>,
    target_hwnd: Option<HWND>,
}

// WinRT capture pool created with CreateFreeThreaded is explicitly multi-thread safe
unsafe impl Send for WgcCapturer {}

impl WgcCapturer {
    pub fn for_monitor(
        d3d: &D3dContext,
        hmonitor: HMONITOR,
        cursor: bool,
    ) -> Result<Self, CaptureError> {
        ensure_winrt_init();
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| CaptureError::Fatal(format!("IGraphicsCaptureItemInterop failed: {e}")))?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmonitor) }
            .map_err(|e| CaptureError::Fatal(format!("CreateForMonitor failed: {e}")))?;
        Self::from_item(d3d, item, cursor, None)
    }

    pub fn for_window(d3d: &D3dContext, hwnd: HWND, cursor: bool) -> Result<Self, CaptureError> {
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err(CaptureError::TargetClosed("window handle no longer valid".to_string()));
        }
        ensure_winrt_init();
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| CaptureError::Fatal(format!("IGraphicsCaptureItemInterop failed: {e}")))?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .map_err(|e| CaptureError::TargetClosed(format!("CreateForWindow failed: {e}")))?;
        Self::from_item(d3d, item, cursor, Some(hwnd))
    }

    fn from_item(
        d3d: &D3dContext,
        item: GraphicsCaptureItem,
        cursor: bool,
        target_hwnd: Option<HWND>,
    ) -> Result<Self, CaptureError> {
        let size = item
            .Size()
            .map_err(|e| CaptureError::Fatal(format!("GraphicsCaptureItem::Size failed: {e}")))?;
        let width = size.Width.max(64) as u32;
        let height = size.Height.max(64) as u32;

        let dxgi_device: IDXGIDevice = d3d
            .device
            .cast()
            .map_err(|e| CaptureError::Fatal(format!("IDXGIDevice cast failed: {e}")))?;
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| CaptureError::Fatal(format!("CreateDirect3D11DeviceFromDXGIDevice: {e}")))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CaptureError::Fatal(format!("IDirect3DDevice cast failed: {e}")))?;

        let pool_size = SizeInt32 {
            Width: width as i32,
            Height: height as i32,
        };
        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            pool_size,
        )
        .map_err(|e| CaptureError::Fatal(format!("CreateFreeThreaded failed: {e}")))?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| CaptureError::Fatal(format!("CreateCaptureSession failed: {e}")))?;

        // Win10 2004+ (IGraphicsCaptureSession2): cursor toggle
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        // Win11 21H2+ (IGraphicsCaptureSession3): disable yellow border when available;
        // silently ignored on Windows 10 Build 19045.
        let _ = session.SetIsBorderRequired(false);

        let closed = Arc::new(AtomicBool::new(false));
        let closed_cb = Arc::clone(&closed);
        let _ = item.Closed(&TypedEventHandler::new(move |_, _| {
            closed_cb.store(true, Ordering::SeqCst);
            Ok(())
        }));

        session
            .StartCapture()
            .map_err(|e| CaptureError::Fatal(format!("GraphicsCaptureSession::StartCapture: {e}")))?;

        Ok(Self {
            device: d3d.device.clone(),
            context: d3d.context.clone(),
            winrt_device,
            _item: item,
            frame_pool,
            session,
            canvas_tex: None,
            width,
            height,
            closed,
            target_hwnd,
        })
    }

    fn ensure_canvas(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D, CaptureError> {
        if let Some(existing) = &self.canvas_tex
            && self.width == w
            && self.height == h
        {
            return Ok(existing.clone());
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| CaptureError::DeviceLost(format!("CreateTexture2D(WGC canvas): {e}")))?;
        let tex = tex.unwrap();
        self.width = w;
        self.height = h;
        self.canvas_tex = Some(tex.clone());
        Ok(tex)
    }
}

impl VideoCapturer for WgcCapturer {
    fn backend_name(&self) -> &'static str {
        "WGC"
    }

    fn initial_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn poll_latest_frame(&mut self) -> Result<Option<CapturedFrame>, CaptureError> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(CaptureError::TargetClosed(
                "captured window or display closed".to_string(),
            ));
        }
        if let Some(hwnd) = self.target_hwnd
            && !unsafe { IsWindow(Some(hwnd)) }.as_bool()
        {
            return Err(CaptureError::TargetClosed("captured window closed".to_string()));
        }

        // Drain queued frames to keep only the freshest frame
        let mut latest_tex: Option<(ID3D11Texture2D, u32, u32)> = None;
        while let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            let content_size = frame.ContentSize().unwrap_or(SizeInt32 {
                Width: self.width as i32,
                Height: self.height as i32,
            });
            let fw = content_size.Width.max(2) as u32;
            let fh = content_size.Height.max(2) as u32;

            if let Ok(surface) = frame.Surface()
                && let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>()
                && let Ok(tex) = unsafe { access.GetInterface::<ID3D11Texture2D>() }
            {
                let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
                unsafe {
                    tex.GetDesc(&mut tex_desc);
                }
                latest_tex = Some((tex, tex_desc.Width.max(2), tex_desc.Height.max(2)));

                if (fw != self.width || fh != self.height) && fw >= 64 && fh >= 64 {
                    let _ = self.frame_pool.Recreate(
                        &self.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        SizeInt32 {
                            Width: fw as i32,
                            Height: fh as i32,
                        },
                    );
                }
            }
            let _ = frame.Close();
        }

        if let Some((src_tex, tw, th)) = latest_tex {
            let canvas = self.ensure_canvas(tw, th)?;
            unsafe {
                self.context.CopyResource(&canvas, &src_tex);
            }
        }

        Ok(self.canvas_tex.as_ref().map(|tex| CapturedFrame {
            texture: tex.clone(),
            width: self.width,
            height: self.height,
        }))
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

fn ensure_winrt_init() {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
}
