use std::ffi::c_void;

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::core::Interface;

use crate::capture::d3d::D3dContext;
use crate::capture::{CaptureError, CapturedFrame, VideoCapturer};

const MAX_CURSOR_BOX: u32 = 256;

struct CursorCache {
    shape_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    data: Vec<u8>,
    pos_x: i32,
    pos_y: i32,
    visible: bool,
}

pub struct DxgiCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    canvas_tex: ID3D11Texture2D,
    cursor_staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    capture_cursor: bool,
    has_frame: bool,
    cursor: CursorCache,
}

impl DxgiCapturer {
    pub fn new(
        d3d: &D3dContext,
        output_index: u32,
        capture_cursor: bool,
    ) -> Result<Self, CaptureError> {
        let output = unsafe { d3d.adapter.EnumOutputs(output_index) }
            .map_err(|e| classify_dxgi_error("EnumOutputs", e))?;
        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| CaptureError::Fatal(format!("IDXGIOutput1 cast failed: {e}")))?;

        let dupl = unsafe { output1.DuplicateOutput(&d3d.device) }
            .map_err(|e| classify_dxgi_error("DuplicateOutput", e))?;

        let dupl_desc = unsafe { dupl.GetDesc() };
        let width = dupl_desc.ModeDesc.Width.max(64);
        let height = dupl_desc.ModeDesc.Height.max(64);

        let canvas_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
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
        let mut canvas_tex: Option<ID3D11Texture2D> = None;
        unsafe { d3d.device.CreateTexture2D(&canvas_desc, None, Some(&mut canvas_tex)) }
            .map_err(|e| CaptureError::Fatal(format!("CreateTexture2D(DXGI canvas) failed: {e}")))?;
        let canvas_tex = canvas_tex.unwrap();

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: MAX_CURSOR_BOX,
            Height: MAX_CURSOR_BOX,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut cursor_staging: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.device
                .CreateTexture2D(&staging_desc, None, Some(&mut cursor_staging))
        }
        .map_err(|e| CaptureError::Fatal(format!("CreateTexture2D(cursor staging) failed: {e}")))?;

        Ok(Self {
            device: d3d.device.clone(),
            context: d3d.context.clone(),
            dupl,
            canvas_tex,
            cursor_staging: cursor_staging.unwrap(),
            width,
            height,
            capture_cursor,
            has_frame: false,
            cursor: CursorCache {
                shape_type: 0,
                width: 0,
                height: 0,
                pitch: 0,
                data: Vec::new(),
                pos_x: 0,
                pos_y: 0,
                visible: false,
            },
        })
    }

    fn update_pointer(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        if info.LastMouseUpdateTime != 0 {
            self.cursor.visible = info.PointerPosition.Visible.as_bool();
            self.cursor.pos_x = info.PointerPosition.Position.x;
            self.cursor.pos_y = info.PointerPosition.Position.y;
        }
        if info.PointerShapeBufferSize > 0 {
            let needed = info.PointerShapeBufferSize as usize;
            self.cursor.data.resize(needed, 0);
            let mut actual = 0u32;
            let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let ok = unsafe {
                self.dupl.GetFramePointerShape(
                    needed as u32,
                    self.cursor.data.as_mut_ptr() as *mut c_void,
                    &mut actual,
                    &mut shape_info,
                )
            }
            .is_ok();
            if ok {
                self.cursor.shape_type = shape_info.Type;
                self.cursor.width = shape_info.Width;
                self.cursor.height =
                    if shape_info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
                        shape_info.Height / 2
                    } else {
                        shape_info.Height
                    };
                self.cursor.pitch = shape_info.Pitch;
            }
        }
    }

    fn composite_cursor(&mut self, desktop_tex: &ID3D11Texture2D) {
        if !self.capture_cursor
            || !self.cursor.visible
            || self.cursor.width == 0
            || self.cursor.height == 0
            || self.cursor.data.is_empty()
        {
            return;
        }

        let cw = self.cursor.width.min(MAX_CURSOR_BOX) as i32;
        let ch = self.cursor.height.min(MAX_CURSOR_BOX) as i32;
        let x0 = self.cursor.pos_x.max(0);
        let y0 = self.cursor.pos_y.max(0);
        let x1 = (self.cursor.pos_x + cw).min(self.width as i32);
        let y1 = (self.cursor.pos_y + ch).min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let patch_w = (x1 - x0) as u32;
        let patch_h = (y1 - y0) as u32;
        let off_x = (x0 - self.cursor.pos_x) as u32;
        let off_y = (y0 - self.cursor.pos_y) as u32;

        let src_box = D3D11_BOX {
            left: x0 as u32,
            top: y0 as u32,
            front: 0,
            right: x1 as u32,
            bottom: y1 as u32,
            back: 1,
        };

        unsafe {
            let _ = &self.device;
            self.context.CopySubresourceRegion(
                &self.cursor_staging,
                0,
                0,
                0,
                0,
                desktop_tex,
                0,
                Some(&src_box),
            );

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(&self.cursor_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return;
            }

            let mut patch = vec![0u8; (patch_w * patch_h * 4) as usize];
            for py in 0..patch_h {
                let src_row = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add((py * mapped.RowPitch) as usize),
                    (patch_w * 4) as usize,
                );
                let dst_row =
                    &mut patch[(py * patch_w * 4) as usize..((py + 1) * patch_w * 4) as usize];
                dst_row.copy_from_slice(src_row);
            }
            self.context.Unmap(&self.cursor_staging, 0);

            blend_cursor_into_patch(&self.cursor, &mut patch, patch_w, patch_h, off_x, off_y);

            self.context.UpdateSubresource(
                &self.canvas_tex,
                0,
                Some(&src_box),
                patch.as_ptr() as *const c_void,
                patch_w * 4,
                0,
            );
        }
    }
}

impl VideoCapturer for DxgiCapturer {
    fn backend_name(&self) -> &'static str {
        "DXGI"
    }

    fn initial_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn poll_latest_frame(&mut self) -> Result<Option<CapturedFrame>, CaptureError> {
        let timeout_ms = if self.has_frame { 0 } else { 50 };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        match unsafe { self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {
                self.update_pointer(&info);
                if let Some(res) = resource
                    && let Ok(desktop_tex) = res.cast::<ID3D11Texture2D>()
                {
                    // Copy desktop surface whenever desktop pixels OR pointer updated
                    if info.LastPresentTime != 0 || !self.has_frame || self.capture_cursor {
                        unsafe {
                            self.context.CopyResource(&self.canvas_tex, &desktop_tex);
                        }
                        self.composite_cursor(&desktop_tex);
                        self.has_frame = true;
                    }
                }
                let _ = unsafe { self.dupl.ReleaseFrame() };
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
            Err(e) => return Err(classify_dxgi_error("AcquireNextFrame", e)),
        }

        if self.has_frame {
            Ok(Some(CapturedFrame {
                texture: self.canvas_tex.clone(),
                width: self.width,
                height: self.height,
            }))
        } else {
            Ok(None)
        }
    }
}

fn blend_cursor_into_patch(
    cur: &CursorCache,
    patch: &mut [u8],
    patch_w: u32,
    patch_h: u32,
    off_x: u32,
    off_y: u32,
) {
    let ty = cur.shape_type;
    for py in 0..patch_h {
        let cy = py + off_y;
        if cy >= cur.height {
            break;
        }
        for px in 0..patch_w {
            let cx = px + off_x;
            if cx >= cur.width {
                break;
            }
            let dst = &mut patch[((py * patch_w + px) * 4) as usize..((py * patch_w + px + 1) * 4) as usize];

            if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
                let s_off = (cy * cur.pitch + cx * 4) as usize;
                if s_off + 4 <= cur.data.len() {
                    let sb = cur.data[s_off] as f32;
                    let sg = cur.data[s_off + 1] as f32;
                    let sr = cur.data[s_off + 2] as f32;
                    let sa = cur.data[s_off + 3] as f32 / 255.0;
                    dst[0] = (sb + dst[0] as f32 * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                    dst[1] = (sg + dst[1] as f32 * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                    dst[2] = (sr + dst[2] as f32 * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                    dst[3] = 255;
                }
            } else if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                let s_off = (cy * cur.pitch + cx * 4) as usize;
                if s_off + 4 <= cur.data.len() {
                    let mask = cur.data[s_off + 3];
                    if mask != 0 {
                        dst[0] ^= cur.data[s_off];
                        dst[1] ^= cur.data[s_off + 1];
                        dst[2] ^= cur.data[s_off + 2];
                    } else {
                        dst[0] = cur.data[s_off];
                        dst[1] = cur.data[s_off + 1];
                        dst[2] = cur.data[s_off + 2];
                    }
                    dst[3] = 255;
                }
            } else if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
                let byte_x = (cx / 8) as usize;
                let bit = 0x80u8 >> (cx % 8);
                let and_off = (cy * cur.pitch) as usize + byte_x;
                let xor_off = ((cy + cur.height) * cur.pitch) as usize + byte_x;
                if xor_off < cur.data.len() {
                    let and_b = (cur.data[and_off] & bit) != 0;
                    let xor_b = (cur.data[xor_off] & bit) != 0;
                    match (and_b, xor_b) {
                        (false, false) => {
                            dst[0] = 0;
                            dst[1] = 0;
                            dst[2] = 0;
                        }
                        (false, true) => {
                            dst[0] = 255;
                            dst[1] = 255;
                            dst[2] = 255;
                        }
                        (true, true) => {
                            dst[0] ^= 255;
                            dst[1] ^= 255;
                            dst[2] ^= 255;
                        }
                        (true, false) => {}
                    }
                    dst[3] = 255;
                }
            }
        }
    }
}

fn classify_dxgi_error(ctx: &str, err: windows::core::Error) -> CaptureError {
    let code = err.code();
    if code == DXGI_ERROR_ACCESS_LOST
        || code == DXGI_ERROR_ACCESS_DENIED
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
        || code == DXGI_ERROR_SESSION_DISCONNECTED
    {
        CaptureError::DeviceLost(format!("{ctx}: {err}"))
    } else {
        CaptureError::Fatal(format!("{ctx}: {err}"))
    }
}
