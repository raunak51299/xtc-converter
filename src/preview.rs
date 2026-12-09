//! Preview mapping: decoded e-ink pages to egui color images.
//!
//! The app decodes the exact encoded page bytes held by the worker
//! (XTG/XTH) with [`xtc_core::decode_page`] and maps the result with
//! [`page_to_color_image`], so what is previewed is what would be
//! exported.

use eframe::egui;
use xtc_core::GrayImage;

/// Map a decoded grayscale page to an [`egui::ColorImage`] (opaque grey).
pub fn page_to_color_image(img: &GrayImage) -> egui::ColorImage {
    egui::ColorImage {
        size: [img.width as usize, img.height as usize],
        pixels: img
            .pixels
            .iter()
            .map(|&p| egui::Color32::from_gray(p))
            .collect(),
    }
}

/// Decode exact encoded page bytes (XTG/XTH, as streamed by the worker)
/// and map them to an [`egui::ColorImage`] for preview/upload.
pub fn page_bytes_to_color_image(data: &[u8]) -> Result<egui::ColorImage, xtc_core::DecodeError> {
    let gray = xtc_core::decode::decode_page(data)?;
    Ok(page_to_color_image(&gray))
}

#[cfg(test)]
mod tests {
    use xtc_core::GrayImage;

    #[test]
    fn maps_four_greys_to_rgba() {
        let img = GrayImage {
            width: 4,
            height: 1,
            pixels: vec![255, 170, 85, 0],
        };
        let ci = super::page_to_color_image(&img);
        assert_eq!(ci.size, [4, 1]);
        let px: Vec<_> = ci
            .pixels
            .iter()
            .map(|p| (p.r(), p.g(), p.b(), p.a()))
            .collect();
        assert_eq!(
            px,
            vec![
                (255, 255, 255, 255),
                (170, 170, 170, 255),
                (85, 85, 85, 255),
                (0, 0, 0, 255)
            ]
        );
    }
}
