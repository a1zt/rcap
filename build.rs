use std::env;
use std::fs::{self, File};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=logo.png");
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing"));
    let logo_path = manifest_dir.join("logo.png");

    let (src_w, src_h, rgba) = decode_rgba(&logo_path);
    let crop = tight_square_crop(src_w, src_h, &rgba);

    // Precompute decomposed (ring_alpha, dot_alpha) masks for crisp runtime tray icon rendering
    // without pulling any image/PNG decoder into the runtime binary.
    let mask_sizes: &[u32] = &[16, 20, 24, 32, 48, 64];
    let mut masks_rs = String::from("// Auto-generated from logo.png by build.rs\n\n");
    masks_rs.push_str("pub struct IconMask {\n    pub size: u32,\n    pub ring_alpha: &'static [u8],\n    pub dot_alpha: &'static [u8],\n}\n\n");

    for &sz in mask_sizes {
        let (ring, dot) = downsample_masks(src_w, src_h, &rgba, crop, sz);
        masks_rs.push_str(&format!("static RING_{sz}: [u8; {}] = {:?};\n", ring.len(), ring));
        masks_rs.push_str(&format!("static DOT_{sz}: [u8; {}] = {:?};\n", dot.len(), dot));
    }

    masks_rs.push_str("\npub static ICON_MASKS: &[IconMask] = &[\n");
    for &sz in mask_sizes {
        masks_rs.push_str(&format!(
            "    IconMask {{ size: {sz}, ring_alpha: &RING_{sz}, dot_alpha: &DOT_{sz} }},\n"
        ));
    }
    masks_rs.push_str("];\n");

    fs::write(out_dir.join("tray_masks.rs"), masks_rs).expect("failed writing tray_masks.rs");

    // Generate multi-size Windows .ico (dark background plate + white ring + orange-red dot for exe icon,
    // or crisp outlined white ring + orange-red dot so it is visible on both light and dark Explorer backgrounds).
    let ico_path = out_dir.join("rcap.ico");
    let ico_sizes: &[u32] = &[16, 24, 32, 48, 64, 256];
    write_ico(&ico_path, src_w, src_h, &rgba, crop, ico_sizes);

    let manifest_path = out_dir.join("rcap.manifest");
    fs::write(&manifest_path, APP_MANIFEST).expect("failed writing rcap.manifest");

    let rc_path = out_dir.join("rcap.rc");
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let manifest_escaped = manifest_path.to_string_lossy().replace('\\', "\\\\");
    let rc_contents = format!(
        "1 ICON \"{ico_escaped}\"\n1 24 \"{manifest_escaped}\"\n"
    );
    fs::write(&rc_path, rc_contents).expect("failed writing rcap.rc");

    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_optional()
        .expect("failed compiling Windows resources");
}

#[derive(Clone, Copy)]
struct CropRect {
    x0: f32,
    y0: f32,
    side: f32,
}

fn decode_rgba(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = BufReader::new(File::open(path).expect("failed to open logo.png"));
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("failed to read logo.png header");
    let buf_len = reader.output_buffer_size().expect("logo.png buffer size overflow");
    let mut raw = vec![0u8; buf_len];
    let info = reader.next_frame(&mut raw).expect("failed decoding logo.png frame");
    let data = &raw[..info.buffer_size()];

    let px_count = (info.width * info.height) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(px_count * 4);
            for c in data.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(px_count * 4);
            for c in data.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(px_count * 4);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => panic!("unsupported PNG color type after EXPAND: {other:?}"),
    };
    (info.width, info.height, rgba)
}

fn tight_square_crop(w: u32, h: u32, rgba: &[u8]) -> CropRect {
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for y in 0..h {
        for x in 0..w {
            let a = rgba[((y * w + x) * 4 + 3) as usize];
            if a > 8 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                found = true;
            }
        }
    }

    if !found {
        let side = w.min(h) as f32;
        return CropRect { x0: 0.0, y0: 0.0, side };
    }

    let bw = (max_x - min_x + 1) as f32;
    let bh = (max_y - min_y + 1) as f32;
    let cx = min_x as f32 + bw * 0.5;
    let cy = min_y as f32 + bh * 0.5;
    let side = bw.max(bh) * 1.08; // 4% clean breathing room on each edge
    CropRect {
        x0: cx - side * 0.5,
        y0: cy - side * 0.5,
        side,
    }
}

fn sample_pixel_masks(w: u32, h: u32, rgba: &[u8], fx: f32, fy: f32) -> (f32, f32) {
    if fx < 0.0 || fy < 0.0 || fx >= w as f32 || fy >= h as f32 {
        return (0.0, 0.0);
    }
    let ix = (fx as u32).min(w - 1);
    let iy = (fy as u32).min(h - 1);
    let idx = ((iy * w + ix) * 4) as usize;
    let r = rgba[idx] as f32 / 255.0;
    let b = rgba[idx + 2] as f32 / 255.0;
    let a = rgba[idx + 3] as f32 / 255.0;
    if a <= 0.001 {
        return (0.0, 0.0);
    }
    // White ring has r ~= b; orange-red center dot has r - b >= ~0.75.
    let dot_weight = ((r - b) / 0.65).clamp(0.0, 1.0);
    let dot_a = a * dot_weight;
    let ring_a = a * (1.0 - dot_weight);
    (ring_a, dot_a)
}

fn downsample_masks(w: u32, h: u32, rgba: &[u8], crop: CropRect, dst: u32) -> (Vec<u8>, Vec<u8>) {
    let scale = crop.side / dst as f32;
    let grid = (scale.ceil() as u32).clamp(4, 16);
    let inv = 1.0 / (grid * grid) as f32;

    let mut ring = Vec::with_capacity((dst * dst) as usize);
    let mut dot = Vec::with_capacity((dst * dst) as usize);

    for dy in 0..dst {
        for dx in 0..dst {
            let mut sum_ring = 0.0f32;
            let mut sum_dot = 0.0f32;
            for sy in 0..grid {
                for sx in 0..grid {
                    let ux = (dx as f32 + (sx as f32 + 0.5) / grid as f32) * scale + crop.x0;
                    let uy = (dy as f32 + (sy as f32 + 0.5) / grid as f32) * scale + crop.y0;
                    let (ra, da) = sample_pixel_masks(w, h, rgba, ux, uy);
                    sum_ring += ra;
                    sum_dot += da;
                }
            }
            ring.push((sum_ring * inv * 255.0).round().clamp(0.0, 255.0) as u8);
            dot.push((sum_dot * inv * 255.0).round().clamp(0.0, 255.0) as u8);
        }
    }
    (ring, dot)
}

fn write_ico(path: &Path, w: u32, h: u32, rgba: &[u8], crop: CropRect, sizes: &[u32]) {
    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &sz in sizes {
        let (ring, dot) = downsample_masks(w, h, rgba, crop, sz);
        // Render .exe icon onto a sleek rounded dark charcoal badge (#181A1F) so both white 'rc'
        // and orange-red center dot look crisp in Explorer / Task Manager on light & dark themes.
        let mut dib = Vec::new();
        let row_and_stride = ((sz + 31) / 32) * 4;
        let xor_bytes = sz * sz * 4;
        let and_bytes = row_and_stride * sz;

        // BITMAPINFOHEADER (40 bytes)
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(sz as i32).to_le_bytes());
        dib.extend_from_slice(&((sz * 2) as i32).to_le_bytes()); // height * 2 (XOR + AND)
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&(xor_bytes + and_bytes).to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());

        let half = sz as f32 * 0.5;
        let badge_radius = half * 0.96;

        // Bottom-up BGRA rows
        for y_rev in 0..sz {
            let y = sz - 1 - y_rev;
            for x in 0..sz {
                let idx = (y * sz + x) as usize;
                let dx = x as f32 + 0.5 - half;
                let dy = y as f32 + 0.5 - half;
                let dist = (dx * dx + dy * dy).sqrt();
                let bg_a = (badge_radius + 0.6 - dist).clamp(0.0, 1.0);

                let ra = ring[idx] as f32 / 255.0;
                let da = dot[idx] as f32 / 255.0;

                // Base dark plate #1A1D24
                let mut r = 26.0 * bg_a;
                let mut g = 29.0 * bg_a;
                let mut b = 36.0 * bg_a;
                let mut a = bg_a;

                // Composite white ring (#FFFFFF)
                r = 255.0 * ra + r * (1.0 - ra);
                g = 255.0 * ra + g * (1.0 - ra);
                b = 255.0 * ra + b * (1.0 - ra);
                a = ra + a * (1.0 - ra);

                // Composite orange-red center dot (#F04E1F)
                r = 240.0 * da + r * (1.0 - da);
                g = 78.0 * da + g * (1.0 - da);
                b = 31.0 * da + b * (1.0 - da);
                a = da + a * (1.0 - da);

                let (out_r, out_g, out_b, out_a) = if a > 0.001 {
                    (
                        (r / a).round().clamp(0.0, 255.0) as u8,
                        (g / a).round().clamp(0.0, 255.0) as u8,
                        (b / a).round().clamp(0.0, 255.0) as u8,
                        (a * 255.0).round().clamp(0.0, 255.0) as u8,
                    )
                } else {
                    (0, 0, 0, 0)
                };
                dib.extend_from_slice(&[out_b, out_g, out_r, out_a]);
            }
        }

        // AND mask (all 0s; alpha channel drives transparency)
        dib.resize(dib.len() + and_bytes as usize, 0u8);
        images.push((sz, dib));
    }

    let mut file = File::create(path).expect("failed creating rcap.ico");
    // ICONDIR header (6 bytes)
    file.write_all(&0u16.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap(); // type = 1 (ICON)
    file.write_all(&(images.len() as u16).to_le_bytes()).unwrap();

    let mut offset = 6u32 + (images.len() as u32) * 16;
    for (sz, data) in &images {
        let dim_byte = if *sz >= 256 { 0u8 } else { *sz as u8 };
        file.write_all(&[dim_byte, dim_byte, 0, 0]).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap(); // planes
        file.write_all(&32u16.to_le_bytes()).unwrap(); // bit count
        file.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
        file.write_all(&offset.to_le_bytes()).unwrap();
        offset += data.len() as u32;
    }

    for (_, data) in &images {
        file.write_all(data).unwrap();
    }
}

const APP_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="rcap.app" version="0.1.0.0" processorArchitecture="amd64"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;
