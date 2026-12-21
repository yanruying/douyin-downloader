//! 纯 Rust 合成通用动态照片（Android / Google Motion Photo JPG）。
//!
//! 规范：标准 JPEG（`FF D8 ... FF D9`）的 `APP1` 段中写入 Adobe XMP
//! （含 `GCamera:MicroVideo="1"`、`GCamera:MicroVideoOffset` 与 `Container:Directory`），
//! 并在 JPEG 文件末尾直接拼接原始 MP4 字节。
//!
//! 兼容性：Google Photos / 小米 / OPPO / vivo / 三星 / 鸿蒙及微信发图普遍识别为实况/动态图；
//! 普通 Windows 看图软件直接当作正常静态 JPG 打开，无损坏风险；全程零外部进程/ffmpeg。

use crate::error::{AppError, AppResult};

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// 构造包含 Motion Photo / MicroVideo 元数据的 XMP APP1 段（含 `FF E1` 与 2 字节大端长度）。
fn build_xmp_app1(mp4_len: usize) -> AppResult<Vec<u8>> {
    let xmp = format!(
        concat!(
            r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>"#,
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">"#,
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description rdf:about="" "#,
            r#"xmlns:GCamera="http://ns.google.com/photos/1.0/camera/" "#,
            r#"xmlns:Container="http://ns.google.com/photos/1.0/container/" "#,
            r#"xmlns:Item="http://ns.google.com/photos/1.0/container/item/" "#,
            r#"GCamera:MotionPhoto="1" "#,
            r#"GCamera:MotionPhotoVersion="1" "#,
            r#"GCamera:MotionPhotoPresentationTimestampUs="0" "#,
            r#"GCamera:MicroVideo="1" "#,
            r#"GCamera:MicroVideoVersion="1" "#,
            r#"GCamera:MicroVideoOffset="{len}" "#,
            r#"GCamera:MicroVideoPresentationTimestampUs="0">"#,
            r#"<Container:Directory><rdf:Seq>"#,
            r#"<rdf:li rdf:parseType="Resource"><Container:Item Item:Semantic="Primary" Item:Mime="image/jpeg" Item:Length="0" Item:Padding="0"/></rdf:li>"#,
            r#"<rdf:li rdf:parseType="Resource"><Container:Item Item:Semantic="MotionPhoto" Item:Mime="video/mp4" Item:Length="{len}" Item:Padding="0"/></rdf:li>"#,
            r#"</rdf:Seq></Container:Directory>"#,
            r#"</rdf:Description></rdf:RDF></x:xmpmeta>"#,
            r#"<?xpacket end="w"?>"#,
        ),
        len = mp4_len
    );

    let payload_len = XMP_HEADER.len() + xmp.len();
    let seg_len = payload_len + 2;
    if seg_len > u16::MAX as usize {
        return Err(AppError::msg("Motion Photo XMP 元数据超出 APP1 上限"));
    }

    let mut seg = Vec::with_capacity(2 + seg_len);
    seg.extend_from_slice(&[0xFF, 0xE1]);
    seg.extend_from_slice(&(seg_len as u16).to_be_bytes());
    seg.extend_from_slice(XMP_HEADER);
    seg.extend_from_slice(xmp.as_bytes());
    Ok(seg)
}

/// 将静态 JPEG 字节与 MP4 视频字节合成为单个通用 Motion Photo `.jpg` 文件字节。
/// 若图片不是有效 JPEG（未以 `FF D8` 开头，例如 WebP/PNG），返回错误由调用方优雅回退。
pub fn synthesize_motion_photo(jpeg: &[u8], mp4: &[u8]) -> AppResult<Vec<u8>> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return Err(AppError::msg("实况静态图不是标准 JPEG，无法合成 Motion Photo"));
    }
    if mp4.is_empty() {
        return Err(AppError::msg("实况视频内容为空"));
    }

    let app1 = build_xmp_app1(mp4.len())?;

    // 插入位置：紧跟 SOI（FF D8）之后，若紧邻 APP0（FF E0 JFIF）则放在 APP0 之后以保证 JFIF 头位于最前。
    let mut insert_at = 2usize;
    if jpeg.len() >= 6 && jpeg[2] == 0xFF && jpeg[3] == 0xE0 {
        let len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        let end = 4 + len;
        if len >= 2 && end <= jpeg.len() {
            insert_at = end;
        }
    }

    let mut out = Vec::with_capacity(jpeg.len() + app1.len() + mp4.len());
    out.extend_from_slice(&jpeg[..insert_at]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[insert_at..]);
    out.extend_from_slice(mp4);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_jpeg_with_jfif() -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        v.extend_from_slice(b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00");
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    }

    #[test]
    fn synthesizes_valid_motion_photo_after_jfif_with_correct_offset() {
        let jpg = minimal_jpeg_with_jfif();
        let mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
        let out = synthesize_motion_photo(&jpg, mp4).unwrap();

        // JFIF 保持在 SOI 紧后面
        assert_eq!(&out[0..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
        // 紧接着是 APP1 XMP 段
        assert_eq!(&out[20..22], &[0xFF, 0xE1]);
        let seg_len = u16::from_be_bytes([out[22], out[23]]) as usize;
        let xmp_bytes = &out[24..22 + seg_len];
        let xmp_str = String::from_utf8_lossy(xmp_bytes);
        assert!(xmp_str.contains(&format!(r#"GCamera:MicroVideoOffset="{}""#, mp4.len())));
        assert!(xmp_str.contains(r#"GCamera:MotionPhoto="1""#));
        assert!(xmp_str.contains(&format!(r#"Item:Length="{}""#, mp4.len())));

        // 末尾精确拼接 MP4 字节
        assert_eq!(&out[out.len() - mp4.len()..], mp4);
    }

    #[test]
    fn rejects_non_jpeg_gracefully() {
        let webp = b"RIFF\x12\x34\x56\x78WEBP";
        assert!(synthesize_motion_photo(webp, b"mp4data").is_err());
    }
}
