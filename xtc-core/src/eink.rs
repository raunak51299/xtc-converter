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
}
