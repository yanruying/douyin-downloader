//! 原生媒体缩略图提取：
//!
//! 在 Windows 上直接调用系统 Shell `IShellItemImageFactory::GetImage`（与资源管理器「大图标」同源），
//! 复用 Windows 系统缩略图缓存，支持 MP4 (H.264/H.265)、MOV、MKV、WEBM 与常见图片，
//! 无需在 WebView 内创建 `<video>` 解码器，切换大图标流畅且不丢封面。

use std::path::Path;

/// 去掉 `std::fs::canonicalize` 在 Windows 上产生的 `\\?\` 扩展前缀，
/// 避免 `SHCreateItemFromParsingName` 拒收带 verbatim 前缀的路径。
pub(crate) fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

#[cfg(windows)]
pub fn extract_thumbnail_png(path: &Path, max_edge: i32) -> Option<Vec<u8>> {
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0 .0));
                }
            }
        }
    }

    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
    }

    let clean_path = strip_verbatim_prefix(path);
    let wide: Vec<u16> = OsStr::new(&clean_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com = ComGuard(hr.is_ok());

    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;

    let size = SIZE {
        cx: max_edge.max(64),
        cy: max_edge.max(64),
    };
    let hbitmap = unsafe {
        factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
    }
    .ok()?;
    let _bmp_guard = BitmapGuard(hbitmap);

    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(hbitmap.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut std::ffi::c_void),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let w = bm.bmWidth as usize;
    let h = bm.bmHeight as usize;

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            // 负高度请求 top-down DIB，像素按从上到下顺序输出，无需翻转
            biHeight: -bm.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let hdc = unsafe { GetDC(None) };
    let _dc_guard = DcGuard(hdc);
    let scanlines = unsafe {
        GetDIBits(
            hdc,
            hbitmap,
            0,
            h as u32,
            Some(bgra.as_mut_ptr() as *mut std::ffi::c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if scanlines == 0 {
        return None;
    }

    encode_bgra_as_png(&bgra, w as u32, h as u32)
}

#[cfg(not(windows))]
pub fn extract_thumbnail_png(_path: &Path, _max_edge: i32) -> Option<Vec<u8>> {
    None
}

/// 将 32-bit BGRA 像素编码为快速压缩的 PNG。
///
/// Windows Shell 对视频和 JPEG 生成的 32bpp DIB 往往把 Alpha 字节全置 0；
/// 若直接按 RGBA 输出会变成全透明空白，因此检测到全零 Alpha 时自动改写为 24-bit 不透明 RGB。
fn encode_bgra_as_png(bgra: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    let mut out = Vec::with_capacity((width as usize * height as usize) / 3);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        if has_alpha {
            encoder.set_color(png::ColorType::Rgba);
            let mut rgba = Vec::with_capacity(bgra.len());
            for px in bgra.chunks_exact(4) {
                rgba.push(px[2]);
                rgba.push(px[1]);
                rgba.push(px[0]);
                rgba.push(px[3]);
            }
            let mut writer = encoder.write_header().ok()?;
            writer.write_image_data(&rgba).ok()?;
        } else {
            encoder.set_color(png::ColorType::Rgb);
            let mut rgb = Vec::with_capacity((bgra.len() / 4) * 3);
            for px in bgra.chunks_exact(4) {
                rgb.push(px[2]);
                rgb.push(px[1]);
                rgb.push(px[0]);
            }
            let mut writer = encoder.write_header().ok()?;
            writer.write_image_data(&rgb).ok()?;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_windows_verbatim_prefixes() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\D:\Videos\a.mp4")),
            r"D:\Videos\a.mp4"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\a.mp4")),
            r"\\srv\share\a.mp4"
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"D:\Videos\a.mp4")),
            r"D:\Videos\a.mp4"
        );
    }

    #[test]
    fn encodes_zero_alpha_bgra_as_opaque_rgb_png() {
        // 2x1 像素：纯红 (B=0,G=0,R=255,A=0) 与纯蓝 (B=255,G=0,R=0,A=0)
        let bgra = [0u8, 0, 255, 0, 255, 0, 0, 0];
        let png_bytes = encode_bgra_as_png(&bgra, 2, 1).expect("png encode");
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
        let reader = decoder.read_info().expect("valid png");
        assert_eq!(reader.info().color_type, png::ColorType::Rgb);
        assert_eq!(reader.info().width, 2);
        assert_eq!(reader.info().height, 1);
    }

    #[cfg(windows)]
    #[test]
    fn extracts_shell_thumbnail_for_local_png() {
        let dir = std::env::temp_dir().join("dy_thumb_test");
        let _ = std::fs::create_dir_all(&dir);
        let img = dir.join("sample.png");
        let bgra = vec![20u8, 120, 220, 255].repeat(64 * 64);
        let raw = encode_bgra_as_png(&bgra, 64, 64).unwrap();
        std::fs::write(&img, &raw).unwrap();

        let thumb = extract_thumbnail_png(&img, 256).expect("windows shell should thumbnail png");
        assert!(thumb.starts_with(b"\x89PNG\r\n\x1a\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
