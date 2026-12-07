//! X11 capture into a portable CPU RGB frame. No root access or native SDK needed.
use anyhow::{Context, Result, bail, ensure};
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Path};
use x11rb::{
    connection::Connection,
    protocol::xfixes::ConnectionExt as _,
    protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder, VisualClass, Window},
    rust_connection::RustConnection,
};

const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

pub struct X11Capture {
    connection: RustConnection,
    root: Window,
    screen: usize,
    cursor_supported: bool,
}
impl X11Capture {
    pub fn connect() -> Result<Self> {
        if std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
            || std::env::var_os("WAYLAND_DISPLAY").is_some()
        {
            bail!(
                "Wayland desktop capture requires the ScreenCast portal; XWayland root capture is not supported"
            );
        }
        let (connection, screen) = x11rb::connect(None).context(
            "connect to X11; run in the desktop session with its DISPLAY and XAUTHORITY",
        )?;
        let root = connection.setup().roots[screen].root;
        let cursor_supported = connection
            .xfixes_query_version(2, 0)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some();
        Ok(Self {
            connection,
            root,
            screen,
            cursor_supported,
        })
    }
    pub fn frame_with_cursor(&self) -> Result<Frame> {
        let mut frame = self.frame()?;
        if self.cursor_supported {
            let cursor = self.connection.xfixes_get_cursor_image()?.reply()?;
            composite_cursor(
                &mut frame,
                i32::from(cursor.x) - i32::from(cursor.xhot),
                i32::from(cursor.y) - i32::from(cursor.yhot),
                cursor.width,
                cursor.height,
                &cursor.cursor_image,
            );
        }
        Ok(frame)
    }
    pub fn frame(&self) -> Result<Frame> {
        let geometry = self.connection.get_geometry(self.root)?.reply()?;
        let (width, height) = (geometry.width, geometry.height);
        ensure!(width > 0 && height > 0, "X11 screen has no pixels");
        let maximum_bytes = usize::from(width)
            .checked_mul(usize::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .context("screen size overflow")?;
        ensure!(
            maximum_bytes <= MAX_FRAME_BYTES,
            "screen exceeds capture memory limit"
        );
        let image = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                0,
                0,
                width,
                height,
                u32::MAX,
            )?
            .reply()?;
        let setup = self.connection.setup();
        let format = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == image.depth)
            .context("X11 returned an unknown pixel format")?;
        let visual = setup.roots[self.screen]
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == image.visual)
            .context("X11 returned an unknown visual")?;
        ensure!(
            visual.class == VisualClass::TRUE_COLOR,
            "only TrueColor X11 visuals are supported"
        );
        let rgb = decode(
            &image.data,
            usize::from(width),
            usize::from(height),
            format.bits_per_pixel,
            format.scanline_pad,
            setup.image_byte_order == ImageOrder::LSB_FIRST,
            [visual.red_mask, visual.green_mask, visual.blue_mask],
        )?;
        Ok(Frame { width, height, rgb })
    }
}

// XFixes pixels use premultiplied ARGB; preserve clipping at screen edges.
fn composite_cursor(
    frame: &mut Frame,
    left: i32,
    top: i32,
    width: u16,
    height: u16,
    pixels: &[u32],
) {
    for y in 0..height {
        let target_y = top + i32::from(y);
        if !(0..i32::from(frame.height)).contains(&target_y) {
            continue;
        }
        for x in 0..width {
            let target_x = left + i32::from(x);
            if !(0..i32::from(frame.width)).contains(&target_x) {
                continue;
            }
            let Some(&pixel) = pixels.get(usize::from(y) * usize::from(width) + usize::from(x))
            else {
                continue;
            };
            let alpha = pixel >> 24;
            let offset = (target_y as usize * usize::from(frame.width) + target_x as usize) * 3;
            for (channel, shift) in [16, 8, 0].into_iter().enumerate() {
                let source = (pixel >> shift) & 255;
                frame.rgb[offset + channel] = (source
                    + (u32::from(frame.rgb[offset + channel]) * (255 - alpha) + 127) / 255)
                    .min(255) as u8;
            }
        }
    }
}

fn decode(
    data: &[u8],
    width: usize,
    height: usize,
    bits: u8,
    pad: u8,
    little: bool,
    masks: [u32; 3],
) -> Result<Vec<u8>> {
    ensure!(
        [8, 16, 24, 32].contains(&bits),
        "unsupported X11 pixel size {bits}"
    );
    ensure!([8, 16, 32].contains(&pad), "invalid X11 scanline padding");
    ensure!(width > 0 && height > 0, "empty image");
    let row_bits = width
        .checked_mul(usize::from(bits))
        .context("image width overflow")?;
    let stride = row_bits
        .div_ceil(usize::from(pad))
        .checked_mul(usize::from(pad) / 8)
        .context("stride overflow")?;
    let required = stride.checked_mul(height).context("image size overflow")?;
    ensure!(
        required <= MAX_FRAME_BYTES && data.len() >= required,
        "truncated or excessive X11 image"
    );
    let mut used = 0u32;
    for mask in masks {
        ensure!(mask != 0 && used & mask == 0, "invalid X11 colour masks");
        let value = mask >> mask.trailing_zeros();
        ensure!(
            value & value.wrapping_add(1) == 0,
            "non-contiguous X11 colour mask"
        );
        ensure!(
            bits == 32 || mask >> bits == 0,
            "colour mask exceeds pixel size"
        );
        used |= mask;
    }
    let rgb_len = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .context("RGB size overflow")?;
    ensure!(
        rgb_len <= MAX_FRAME_BYTES,
        "RGB frame exceeds capture memory limit"
    );
    let mut rgb = vec![0; rgb_len];
    let bytes = usize::from(bits) / 8;
    for y in 0..height {
        for x in 0..width {
            let pixel = &data[y * stride + x * bytes..y * stride + (x + 1) * bytes];
            let mut value = 0u32;
            for (i, byte) in pixel.iter().enumerate() {
                let shift = if little { i } else { bytes - i - 1 };
                value |= u32::from(*byte) << (shift * 8);
            }
            for (channel, mask) in masks.iter().enumerate() {
                let max = mask >> mask.trailing_zeros();
                let component = (value & mask) >> mask.trailing_zeros();
                rgb[(y * width + x) * 3 + channel] =
                    ((u64::from(component) * 255 + u64::from(max) / 2) / u64::from(max)) as u8;
            }
        }
    }
    Ok(rgb)
}

pub fn snapshot(output: &Path) -> Result<()> {
    let capture = X11Capture::connect()?;
    let frame = capture.frame()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)
        .with_context(|| format!("create {} (existing files are preserved)", output.display()))?;
    let mut encoder = png::Encoder::new(&mut file, u32::from(frame.width), u32::from(frame.height));
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&frame.rgb)?;
    writer.finish()?;
    file.sync_all()?;
    println!(
        "Saved {}x{} X11 capture to {}",
        frame.width,
        frame.height,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_blending_handles_transparency_and_clipped_hotspots() {
        let mut frame = Frame {
            width: 2,
            height: 1,
            rgb: vec![100; 6],
        };
        composite_cursor(&mut frame, -1, 0, 3, 1, &[0xffff0000, 0x80800000, 0]);
        assert_eq!(frame.rgb, vec![178, 50, 50, 100, 100, 100]);
        composite_cursor(&mut frame, 1, -1, 1, 2, &[0, 0xffffffff]);
        assert_eq!(&frame.rgb[3..], &[255, 255, 255]);
    }

    const RGB888: [u32; 3] = [0xff0000, 0x00ff00, 0x0000ff];

    #[test]
    fn little_endian_bgra_ignores_alpha() {
        let data = [30, 20, 10, 255, 60, 50, 40, 0];
        assert_eq!(
            decode(&data, 2, 1, 32, 32, true, RGB888).unwrap(),
            [10, 20, 30, 40, 50, 60]
        );
    }

    #[test]
    fn big_endian_24bit_skips_row_padding() {
        let data = [1, 2, 3, 255, 4, 5, 6, 255];
        assert_eq!(
            decode(&data, 1, 2, 24, 32, false, RGB888).unwrap(),
            [1, 2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn rgb565_scales_channels() {
        let data = [0x00, 0xf8, 0xe0, 0x07, 0x1f, 0x00];
        assert_eq!(
            decode(&data, 3, 1, 16, 16, true, [0xf800, 0x07e0, 0x001f]).unwrap(),
            [255, 0, 0, 0, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn rejects_truncation_and_invalid_masks() {
        assert!(decode(&[0; 3], 1, 1, 32, 32, true, RGB888).is_err());
        for masks in [
            [0, 0xff00, 0xff],
            [0xff, 0xff, 0xff0000],
            [0xa00000, 0xff00, 0xff],
        ] {
            assert!(decode(&[0; 4], 1, 1, 32, 32, true, masks).is_err());
        }
        assert!(decode(&[0; 2], 1, 1, 16, 16, true, RGB888).is_err());
    }

    #[test]
    fn rejects_invalid_sizes_without_allocating() {
        for (width, height, bits, pad) in [
            (0, 1, 32, 32),
            (1, 0, 32, 32),
            (1, 1, 12, 32),
            (1, 1, 32, 0),
            (usize::MAX, 1, 32, 32),
            (1, usize::MAX, 32, 32),
            (65535, 65535, 32, 32),
        ] {
            assert!(decode(&[], width, height, bits, pad, true, RGB888).is_err());
        }
    }
}
