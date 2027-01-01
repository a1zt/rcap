use windows::Win32::Foundation::{HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, IMFMediaBuffer, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFSTARTUP_NOSOCKET, MFStartup,
};
use windows::core::Interface;

use crate::capture::wide_nul_to_string;

pub struct D3dContext {
    pub adapter: IDXGIAdapter1,
    pub adapter_luid: LUID,
    pub adapter_name: String,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub dxgi_manager: IMFDXGIDeviceManager,
    pub reset_token: u32,
}

#[derive(Clone)]
pub struct Nv12SampleSlot {
    pub texture: ID3D11Texture2D,
    pub mf_buffer: IMFMediaBuffer,
    pub width: u32,
    pub height: u32,
}

struct Nv12PoolItem {
    texture: ID3D11Texture2D,
    output_view: Option<ID3D11VideoProcessorOutputView>,
    mf_buffer: IMFMediaBuffer,
}

pub struct GpuVideoProcessor {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    in_width: u32,
    in_height: u32,
    out_width: u32,
    out_height: u32,
    pool: Vec<Nv12PoolItem>,
    cursor: usize,
}

impl D3dContext {
    pub fn new(adapter_index: Option<u32>) -> Result<Self, String> {
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        }

        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
        let idx = adapter_index.unwrap_or(0);
        let adapter = unsafe { factory.EnumAdapters1(idx) }
            .or_else(|_| unsafe { factory.EnumAdapters1(0) })
            .map_err(|e| format!("EnumAdapters1({idx}) failed: {e}"))?;

        let desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| format!("IDXGIAdapter1::GetDesc1 failed: {e}"))?;
        let adapter_name = wide_nul_to_string(&desc.Description);
        let adapter_luid = desc.AdapterLuid;

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut chosen_fl = D3D_FEATURE_LEVEL_11_0;

        let res = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut chosen_fl),
                Some(&mut context),
            )
        };
        if res.is_err() {
            unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut chosen_fl),
                    Some(&mut context),
                )
            }
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
        }

        let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
        let context =
            context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;

        // Mandatory thread-safety lock for zero-copy sharing between WGC, VideoProcessor, and MFT
        if let Ok(mt) = device.cast::<ID3D10Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let mut reset_token = 0u32;
        let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager) }
            .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
        let dxgi_manager =
            dxgi_manager.ok_or_else(|| "MFCreateDXGIDeviceManager returned null".to_string())?;
        unsafe { dxgi_manager.ResetDevice(&device, reset_token) }
            .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

        Ok(Self {
            adapter,
            adapter_luid,
            adapter_name,
            device,
            context,
            dxgi_manager,
            reset_token,
        })
    }
}

impl GpuVideoProcessor {
    pub fn new(
        d3d: &D3dContext,
        out_width: u32,
        out_height: u32,
        pool_len: usize,
    ) -> Result<Self, String> {
        let out_w = (out_width & !1).max(64);
        let out_h = (out_height & !1).max(64);
        let pool_len = pool_len.clamp(2, 16);

        let video_device: ID3D11VideoDevice = d3d
            .device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice unavailable: {e}"))?;
        let video_context: ID3D11VideoContext = d3d
            .context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext unavailable: {e}"))?;

        let (enumerator, processor) =
            create_vp_objects(&video_device, out_w, out_h, out_w, out_h)?;

        let mut pool = Vec::with_capacity(pool_len);
        for _ in 0..pool_len {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe { d3d.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
                .map_err(|e| format!("CreateTexture2D(NV12 {out_w}x{out_h}) failed: {e}"))?;
            let tex = tex.ok_or_else(|| "CreateTexture2D(NV12) returned null".to_string())?;

            let output_view = create_output_view(&video_device, &enumerator, &tex)?;
            let mf_buffer =
                unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex, 0, false) }
                    .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;

            pool.push(Nv12PoolItem {
                texture: tex,
                output_view: Some(output_view),
                mf_buffer,
            });
        }

        Ok(Self {
            video_device,
            video_context,
            enumerator,
            processor,
            in_width: out_w,
            in_height: out_h,
            out_width: out_w,
            out_height: out_h,
            pool,
            cursor: 0,
        })
    }

    fn ensure_input_size(&mut self, src_w: u32, src_h: u32) -> Result<(), String> {
        if src_w == self.in_width && src_h == self.in_height {
            return Ok(());
        }
        let (enumerator, processor) = create_vp_objects(
            &self.video_device,
            src_w,
            src_h,
            self.out_width,
            self.out_height,
        )?;
        for item in &mut self.pool {
            item.output_view = Some(create_output_view(
                &self.video_device,
                &enumerator,
                &item.texture,
            )?);
        }
        self.enumerator = enumerator;
        self.processor = processor;
        self.in_width = src_w;
        self.in_height = src_h;
        Ok(())
    }

    pub fn convert_bgra_to_nv12(
        &mut self,
        _d3d: &D3dContext,
        src_tex: &ID3D11Texture2D,
        src_width: u32,
        src_height: u32,
    ) -> Result<Nv12SampleSlot, String> {
        let src_w = src_width.max(2);
        let src_h = src_height.max(2);
        self.ensure_input_size(src_w, src_h)?;

        let mut in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        in_desc.Anonymous.Texture2D.MipSlice = 0;
        in_desc.Anonymous.Texture2D.ArraySlice = 0;

        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                src_tex,
                &self.enumerator,
                &in_desc,
                Some(&mut input_view),
            )
        }
        .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
        let input_view = input_view.ok_or_else(|| "input_view was null".to_string())?;

        let idx = self.cursor;
        self.cursor = (self.cursor + 1) % self.pool.len();
        let slot = &self.pool[idx];
        let output_view = slot
            .output_view
            .as_ref()
            .ok_or_else(|| "missing output_view".to_string())?;

        let src_rect = RECT {
            left: 0,
            top: 0,
            right: src_w as i32,
            bottom: src_h as i32,
        };
        let dst_rect = letterbox_rect(src_w, src_h, self.out_width, self.out_height);
        let out_rect = RECT {
            left: 0,
            top: 0,
            right: self.out_width as i32,
            bottom: self.out_height as i32,
        };

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(input_view.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };

        let blt_res = unsafe {
            self.video_context
                .VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&out_rect));
            self.video_context
                .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src_rect));
            self.video_context
                .VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dst_rect));
            self.video_context
                .VideoProcessorBlt(&self.processor, output_view, 0, &[stream])
        };

        // Release our cloned ManuallyDrop reference cleanly
        drop(input_view);

        blt_res.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;

        Ok(Nv12SampleSlot {
            texture: slot.texture.clone(),
            mf_buffer: slot.mf_buffer.clone(),
            width: self.out_width,
            height: self.out_height,
        })
    }
}

fn create_vp_objects(
    video_device: &ID3D11VideoDevice,
    in_w: u32,
    in_h: u32,
    out_w: u32,
    out_h: u32,
) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), String> {
    let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        },
        InputWidth: in_w,
        InputHeight: in_h,
        OutputFrameRate: DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        },
        OutputWidth: out_w,
        OutputHeight: out_h,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };
    let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
        .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
    let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
        .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;
    Ok((enumerator, processor))
}

fn create_output_view(
    video_device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    tex: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorOutputView, String> {
    let mut out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    out_desc.Anonymous.Texture2D.MipSlice = 0;

    let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
    unsafe {
        video_device.CreateVideoProcessorOutputView(
            tex,
            enumerator,
            &out_desc,
            Some(&mut out_view),
        )
    }
    .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
    out_view.ok_or_else(|| "CreateVideoProcessorOutputView returned null".to_string())
}

fn letterbox_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> RECT {
    let sx = dst_w as f64 / src_w.max(1) as f64;
    let sy = dst_h as f64 / src_h.max(1) as f64;
    let scale = sx.min(sy);
    let fit_w = ((src_w as f64 * scale).round() as i32).clamp(2, dst_w as i32);
    let fit_h = ((src_h as f64 * scale).round() as i32).clamp(2, dst_h as i32);
    let left = (dst_w as i32 - fit_w) / 2;
    let top = (dst_h as i32 - fit_h) / 2;
    RECT {
        left,
        top,
        right: left + fit_w,
        bottom: top + fit_h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn gpu_video_processor_converts_and_scales_bgra8_texture_to_nv12() {
        let d3d = D3dContext::new(None).expect("D3dContext::new");
        let mut vp = GpuVideoProcessor::new(&d3d, 640, 360, 4).expect("GpuVideoProcessor::new");

        let src_w = 1280u32;
        let src_h = 720u32;
        let mut pixels = vec![0u8; (src_w * src_h * 4) as usize];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[31, 78, 240, 255]);
        }

        let src_desc = D3D11_TEXTURE2D_DESC {
            Width: src_w,
            Height: src_h,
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
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: src_w * 4,
            SysMemSlicePitch: 0,
        };
        let mut src_tex: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.device
                .CreateTexture2D(&src_desc, Some(&init), Some(&mut src_tex))
                .expect("CreateTexture2D BGRA");
        }
        let src_tex = src_tex.unwrap();

        let slot = vp
            .convert_bgra_to_nv12(&d3d, &src_tex, src_w, src_h)
            .expect("convert_bgra_to_nv12");
        assert_eq!((slot.width, slot.height), (640, 360));

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: 640,
            Height: 360,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .expect("CreateTexture2D staging");
            let staging = staging.unwrap();
            d3d.context.CopyResource(&staging, &slot.texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            d3d.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("Map NV12 staging");
            let y_val = *(mapped.pData as *const u8);
            let uv_offset = (mapped.RowPitch * 360) as usize;
            let u_val = *((mapped.pData as *const u8).add(uv_offset));
            let v_val = *((mapped.pData as *const u8).add(uv_offset + 1));
            d3d.context.Unmap(&staging, 0);

            assert!((85..=160).contains(&y_val), "unexpected NV12 Y={y_val}");
            assert!(
                v_val > 155 && u_val < 125,
                "unexpected NV12 U={u_val}, V={v_val}"
            );
        }
    }
}
