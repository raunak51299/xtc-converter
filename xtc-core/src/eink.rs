/// Quantize a grayscale buffer in place to 2 or 4 e-ink levels, diffusing
/// the quantization error with the Floyd-Steinberg kernel.
///
/// Preconditions: `gray.len() == width * height` and `levels` is 2 or 4.
/// With 2 levels the output values are {0, 255} (threshold 127); with
/// 4 levels they are {0, 85, 170, 255}, using thresholds 42/127/212
/// (`<= 42` -> 0, `<= 127` -> 85, `<= 212` -> 170, else 255).
/// The diffused error is scaled by `strength` and distributed with the
/// 7/3/5/1-over-16 kernel; pixel values are clamped to 0..=255.
pub fn dither_floyd_steinberg(
    gray: &mut [u8],
    width: usize,
    height: usize,
    levels: u8,
    strength: f32,
) {
    debug_assert_eq!(gray.len(), width * height);
    debug_assert!(matches!(levels, 2 | 4));

    let mut buffer: Vec<f32> = gray.iter().map(|&v| v as f32).collect();

    for y in 0..height {
        for x in 0..width {
            let idx = y * width + x;
            let old = buffer[idx].clamp(0.0, 255.0);
            let new = quantize(old, levels);
            gray[idx] = new;

            let error = (old - new as f32) * strength;
            if x + 1 < width {
                buffer[idx + 1] += error * 7.0 / 16.0;
            }
            if y + 1 < height {
                let below = idx + width;
                if x > 0 {
                    buffer[below - 1] += error * 3.0 / 16.0;
                }
                buffer[below] += error * 5.0 / 16.0;
                if x + 1 < width {
                    buffer[below + 1] += error * 1.0 / 16.0;
                }
            }
        }
    }
}

/// Like [`dither_floyd_steinberg`], but the diffused error is computed
/// from the *unclamped* accumulated pixel value instead of the value
/// clamped to 0..=255.
///
/// The clamped variant throws away error whenever diffusion pushes a
/// pixel out of range (common in image gradients: a bright neighbor
/// pushed above 255 loses its excess entirely), which systematically
/// lightens/darkens image tones. Keeping the unclamped error preserves
/// the local average tone — classic Floyd–Steinberg behavior — which
/// is what image areas (covers, photos) need. The quantized level
/// itself is still chosen from the clamped value, so output levels
/// are identical in kind to the clamped variant.
pub fn dither_floyd_steinberg_unclamped(
    gray: &mut [u8],
    width: usize,
    height: usize,
    levels: u8,
    strength: f32,
) {
    debug_assert_eq!(gray.len(), width * height);
    debug_assert!(matches!(levels, 2 | 4));

    let mut buffer: Vec<f32> = gray.iter().map(|&v| v as f32).collect();

    for y in 0..height {
        for x in 0..width {
            let idx = y * width + x;
            let unclamped = buffer[idx];
            let old = unclamped.clamp(0.0, 255.0);
            let new = quantize(old, levels);
            gray[idx] = new;

            let error = (unclamped - new as f32) * strength;
            if x + 1 < width {
                buffer[idx + 1] += error * 7.0 / 16.0;
            }
            if y + 1 < height {
                let below = idx + width;
                if x > 0 {
                    buffer[below - 1] += error * 3.0 / 16.0;
                }
                buffer[below] += error * 5.0 / 16.0;
                if x + 1 < width {
                    buffer[below + 1] += error * 1.0 / 16.0;
                }
            }
        }
    }
}

fn quantize(value: f32, levels: u8) -> u8 {
    if levels == 4 {
        if value <= 42.0 {
            0
        } else if value <= 127.0 {
            85
        } else if value <= 212.0 {
            170
        } else {
            255
        }
    } else if value <= 127.0 {
        0
    } else {
        255
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_mid_gray_becomes_a_mix() {
        let mut gray = vec![128u8; 8 * 8];
        dither_floyd_steinberg(&mut gray, 8, 8, 2, 1.0);
        assert!(gray.contains(&0) && gray.contains(&255));
        let mean = gray.iter().map(|&v| v as i32).sum::<i32>() / gray.len() as i32;
        assert!((mean - 128).abs() <= 15, "mean {mean}");
    }

    #[test]
    fn pure_black_and_white_are_unchanged() {
        let mut black = vec![0u8; 16];
        dither_floyd_steinberg(&mut black, 4, 4, 4, 1.0);
        assert!(black.iter().all(|&v| v == 0));
        let mut white = vec![255u8; 16];
        dither_floyd_steinberg(&mut white, 4, 4, 4, 1.0);
        assert!(white.iter().all(|&v| v == 255));
    }

    #[test]
    fn two_bit_output_uses_only_four_levels() {
        let mut gray: Vec<u8> = (0..64).map(|i| (i * 4) as u8).collect();
        dither_floyd_steinberg(&mut gray, 8, 8, 4, 0.8);
        assert!(gray.iter().all(|v| matches!(v, 0 | 85 | 170 | 255)));
    }

    #[test]
    fn one_pixel_wide_does_not_panic() {
        let mut gray = vec![100u8; 8];
        dither_floyd_steinberg(&mut gray, 1, 8, 2, 1.0);
    }

    #[test]
    fn unclamped_preserves_mid_gray_tone() {
        // 152 is the measured crengine rgbToGray value of the cyan
        // subtitle stroke on the "How Not to Be Wrong" cover: plain
        // 1-bit thresholding (> 127) erases it to white, dithering at
        // full strength must render it as a ~40%-dark mix.
        let mut gray = vec![152u8; 64 * 64];
        dither_floyd_steinberg_unclamped(&mut gray, 64, 64, 2, 1.0);
        let dark = gray.iter().filter(|&&v| v == 0).count();
        let frac = dark as f64 / gray.len() as f64;
        assert!(
            (0.34..=0.46).contains(&frac),
            "152-gray dark fraction {frac} (expected ~103/255 = 0.40)"
        );
        let mean = gray.iter().map(|&v| v as i32).sum::<i32>() / gray.len() as i32;
        assert!((mean - 152).abs() <= 12, "mean {mean}");
    }

    #[test]
    fn unclamped_diffuses_error_from_out_of_range_values() {
        // Distinguishing case: pixel0 (120 -> 0, err +120) pushes
        // pixel1 to 240 + 52.5 = 292.5. Clamped FS loses the excess
        // (err 0), so pixel2 stays 115 -> 0. Unclamped FS diffuses
        // (292.5 - 255) * 7/16 = 16.4 into pixel2: 115 + 16.4 = 131.4
        // -> 255.
        let mut unclamped = vec![120u8, 240, 115];
        dither_floyd_steinberg_unclamped(&mut unclamped, 3, 1, 2, 1.0);
        assert_eq!(unclamped, vec![0, 255, 255]);

        let mut clamped = vec![120u8, 240, 115];
        dither_floyd_steinberg(&mut clamped, 3, 1, 2, 1.0);
        assert_eq!(clamped, vec![0, 255, 0]);
    }

    #[test]
    fn unclamped_pure_black_and_white_unchanged() {
        let mut black = vec![0u8; 16];
        dither_floyd_steinberg_unclamped(&mut black, 4, 4, 2, 1.0);
        assert!(black.iter().all(|&v| v == 0));
        let mut white = vec![255u8; 16];
        dither_floyd_steinberg_unclamped(&mut white, 4, 4, 2, 1.0);
        assert!(white.iter().all(|&v| v == 255));
    }
}
