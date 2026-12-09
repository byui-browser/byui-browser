//! CSS `filter` functions applied to a rasterized layer (Filter Effects 1).
//!
//! Layers are RGBA8 with straight alpha. Color-matrix functions work on
//! straight color; `blur()` and `drop-shadow()` work in premultiplied
//! alpha. Blur approximates a Gaussian with three box passes, and treats
//! pixels outside the layer as transparent, so a layer's edges fade rather
//! than extend.

use paint::FilterFunction;

/// The most device pixels a blur box may span, bounding the cost.
const MAX_BOX: usize = 255;

/// Applies `filters` in order to the straight-alpha RGBA8 `pixels` of a
/// `width` by `height` layer. Lengths in the filters are CSS pixels and
/// are multiplied by `scale` to get device pixels.
pub(crate) fn apply(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    filters: &[FilterFunction],
    scale: f32,
) {
    if width == 0 || height == 0 || pixels.len() != width * height * 4 {
        return;
    }
    for filter in filters {
        match *filter {
            FilterFunction::Blur(sigma) => {
                let mut buffer = premultiplied(pixels);
                blur(&mut buffer, width, height, sigma * scale);
                unpremultiply(&buffer, pixels);
            }
            FilterFunction::DropShadow {
                offset_x,
                offset_y,
                blur: sigma,
                color,
            } => drop_shadow(
                pixels,
                width,
                height,
                [offset_x * scale, offset_y * scale],
                sigma * scale,
                [color.r, color.g, color.b, color.a],
            ),
            _ => {
                let matrix = color_matrix(filter);
                for pixel in pixels.as_chunks_mut::<4>().0.iter_mut() {
                    let input = [
                        f32::from(pixel[0]) / 255.0,
                        f32::from(pixel[1]) / 255.0,
                        f32::from(pixel[2]) / 255.0,
                        f32::from(pixel[3]) / 255.0,
                    ];
                    for (channel, row) in matrix.iter().enumerate() {
                        let value = row[0] * input[0]
                            + row[1] * input[1]
                            + row[2] * input[2]
                            + row[3] * input[3]
                            + row[4];
                        pixel[channel] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            }
        }
    }
}

/// The 4x5 matrix (rows R, G, B, A; columns R, G, B, A, offset) of a
/// color-matrix function, from Filter Effects 1 §10 and the shorthand
/// definitions in §5. Spatial functions give the identity.
fn color_matrix(filter: &FilterFunction) -> [[f32; 5]; 4] {
    let identity = [
        [1.0, 0.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0, 0.0],
    ];
    let mut m = identity;
    match *filter {
        FilterFunction::Opacity(amount) => m[3][3] = amount.clamp(0.0, 1.0),
        FilterFunction::Brightness(amount) => {
            for (channel, row) in m.iter_mut().enumerate().take(3) {
                row[channel] = amount;
            }
        }
        FilterFunction::Contrast(amount) => {
            for (channel, row) in m.iter_mut().enumerate().take(3) {
                row[channel] = amount;
                row[4] = 0.5 - 0.5 * amount;
            }
        }
        FilterFunction::Invert(amount) => {
            let amount = amount.clamp(0.0, 1.0);
            for (channel, row) in m.iter_mut().enumerate().take(3) {
                row[channel] = 1.0 - 2.0 * amount;
                row[4] = amount;
            }
        }
        FilterFunction::Grayscale(amount) => {
            let a = 1.0 - amount.clamp(0.0, 1.0);
            m[0] = [
                0.2126 + 0.7874 * a,
                0.7152 - 0.7152 * a,
                0.0722 - 0.0722 * a,
                0.0,
                0.0,
            ];
            m[1] = [
                0.2126 - 0.2126 * a,
                0.7152 + 0.2848 * a,
                0.0722 - 0.0722 * a,
                0.0,
                0.0,
            ];
            m[2] = [
                0.2126 - 0.2126 * a,
                0.7152 - 0.7152 * a,
                0.0722 + 0.9278 * a,
                0.0,
                0.0,
            ];
        }
        FilterFunction::Sepia(amount) => {
            let a = 1.0 - amount.clamp(0.0, 1.0);
            m[0] = [
                0.393 + 0.607 * a,
                0.769 - 0.769 * a,
                0.189 - 0.189 * a,
                0.0,
                0.0,
            ];
            m[1] = [
                0.349 - 0.349 * a,
                0.686 + 0.314 * a,
                0.168 - 0.168 * a,
                0.0,
                0.0,
            ];
            m[2] = [
                0.272 - 0.272 * a,
                0.534 - 0.534 * a,
                0.131 + 0.869 * a,
                0.0,
                0.0,
            ];
        }
        FilterFunction::Saturate(s) => {
            m[0] = [
                0.213 + 0.787 * s,
                0.715 - 0.715 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
            ];
            m[1] = [
                0.213 - 0.213 * s,
                0.715 + 0.285 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
            ];
            m[2] = [
                0.213 - 0.213 * s,
                0.715 - 0.715 * s,
                0.072 + 0.928 * s,
                0.0,
                0.0,
            ];
        }
        FilterFunction::HueRotate(degrees) => {
            let (sin, cos) = degrees.to_radians().sin_cos();
            m[0] = [
                0.213 + cos * 0.787 - sin * 0.213,
                0.715 - cos * 0.715 - sin * 0.715,
                0.072 - cos * 0.072 + sin * 0.928,
                0.0,
                0.0,
            ];
            m[1] = [
                0.213 - cos * 0.213 + sin * 0.143,
                0.715 + cos * 0.285 + sin * 0.140,
                0.072 - cos * 0.072 - sin * 0.283,
                0.0,
                0.0,
            ];
            m[2] = [
                0.213 - cos * 0.213 - sin * 0.787,
                0.715 - cos * 0.715 + sin * 0.715,
                0.072 + cos * 0.928 + sin * 0.072,
                0.0,
                0.0,
            ];
        }
        FilterFunction::Blur(_) | FilterFunction::DropShadow { .. } => {}
    }
    m
}

fn premultiplied(pixels: &[u8]) -> Vec<f32> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let alpha = f32::from(p[3]) / 255.0;
            [
                f32::from(p[0]) * alpha,
                f32::from(p[1]) * alpha,
                f32::from(p[2]) * alpha,
                f32::from(p[3]),
            ]
        })
        .collect()
}

fn unpremultiply(buffer: &[f32], pixels: &mut [u8]) {
    for (source, pixel) in buffer
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks_mut::<4>().0.iter_mut())
    {
        let alpha = source[3] / 255.0;
        if alpha <= 0.0 {
            pixel.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        for channel in 0..3 {
            pixel[channel] = (source[channel] / alpha).round().clamp(0.0, 255.0) as u8;
        }
        pixel[3] = source[3].round().clamp(0.0, 255.0) as u8;
    }
}

/// Blurs a premultiplied 4-channel float buffer with standard deviation
/// `sigma` device pixels, using three box passes per axis.
fn blur(buffer: &mut [f32], width: usize, height: usize, sigma: f32) {
    if sigma <= 0.0 || !sigma.is_finite() {
        return;
    }
    let size = ((sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor() as usize)
        .clamp(1, MAX_BOX);
    if size <= 1 {
        return;
    }
    let mut line = vec![0.0_f32; width.max(height) * 4];
    for _ in 0..3 {
        for y in 0..height {
            let row = &mut buffer[y * width * 4..(y + 1) * width * 4];
            box_pass(row, &mut line[..width * 4], width, 4, size);
        }
        let mut column = vec![0.0_f32; height * 4];
        for x in 0..width {
            for y in 0..height {
                column[y * 4..y * 4 + 4]
                    .copy_from_slice(&buffer[(y * width + x) * 4..(y * width + x) * 4 + 4]);
            }
            box_pass(&mut column, &mut line[..height * 4], height, 4, size);
            for y in 0..height {
                buffer[(y * width + x) * 4..(y * width + x) * 4 + 4]
                    .copy_from_slice(&column[y * 4..y * 4 + 4]);
            }
        }
    }
}

/// Averages each sample of `data` (`length` samples of `stride` channels)
/// with the `size`-wide window centered on it; outside is zero.
fn box_pass(data: &mut [f32], scratch: &mut [f32], length: usize, stride: usize, size: usize) {
    let before = size / 2;
    let after = size - 1 - before;
    let inverse = 1.0 / size as f32;
    for channel in 0..stride {
        let mut sum = 0.0_f32;
        for i in 0..=after.min(length.saturating_sub(1)) {
            sum += data[i * stride + channel];
        }
        for i in 0..length {
            scratch[i * stride + channel] = sum * inverse;
            if i + after + 1 < length {
                sum += data[(i + after + 1) * stride + channel];
            }
            if i >= before {
                sum -= data[(i - before) * stride + channel];
            }
        }
    }
    data.copy_from_slice(&scratch[..length * stride]);
}

fn drop_shadow(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    offset: [f32; 2],
    sigma: f32,
    color: [u8; 4],
) {
    // The shadow: the alpha mask moved by the offset, blurred, then tinted.
    let (dx, dy) = (offset[0].round() as i64, offset[1].round() as i64);
    let mut mask = vec![0.0_f32; width * height * 4];
    for y in 0..height as i64 {
        for x in 0..width as i64 {
            let (sx, sy) = (x - dx, y - dy);
            if sx < 0 || sy < 0 || sx >= width as i64 || sy >= height as i64 {
                continue;
            }
            mask[(y as usize * width + x as usize) * 4 + 3] =
                f32::from(pixels[(sy as usize * width + sx as usize) * 4 + 3]);
        }
    }
    blur(&mut mask, width, height, sigma);
    let tint = f32::from(color[3]) / 255.0;
    for (pixel, shadow) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask.as_chunks::<4>().0.iter())
    {
        let shadow_alpha = shadow[3] / 255.0 * tint;
        let source_alpha = f32::from(pixel[3]) / 255.0;
        let out_alpha = source_alpha + shadow_alpha * (1.0 - source_alpha);
        if out_alpha <= 0.0 {
            continue;
        }
        for channel in 0..3 {
            let source = f32::from(pixel[channel]) * source_alpha;
            let under = f32::from(color[channel]) * shadow_alpha * (1.0 - source_alpha);
            pixel[channel] = ((source + under) / out_alpha).round().clamp(0.0, 255.0) as u8;
        }
        pixel[3] = (out_alpha * 255.0).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pixel: [u8; 4], filter: FilterFunction) -> [u8; 4] {
        let mut pixels = pixel;
        apply(&mut pixels, 1, 1, &[filter], 1.0);
        pixels
    }

    #[test]
    fn color_matrix_functions_transform_pixels() {
        assert_eq!(
            run([10, 20, 30, 255], FilterFunction::Invert(1.0)),
            [245, 235, 225, 255]
        );
        assert_eq!(
            run([100, 100, 100, 255], FilterFunction::Brightness(0.5)),
            [50, 50, 50, 255]
        );
        assert_eq!(
            run([255, 0, 0, 255], FilterFunction::Grayscale(1.0)),
            [54, 54, 54, 255]
        );
        assert_eq!(
            run([200, 100, 50, 200], FilterFunction::Opacity(0.5))[3],
            100
        );
        assert_eq!(
            run([255, 0, 0, 255], FilterFunction::HueRotate(0.0)),
            [255, 0, 0, 255]
        );
        let sepia = run([128, 128, 128, 255], FilterFunction::Sepia(1.0));
        assert!(sepia[0] > sepia[1] && sepia[1] > sepia[2]);
        assert_eq!(run([255, 0, 0, 255], FilterFunction::Saturate(0.0))[0], 54);
    }

    #[test]
    fn blur_spreads_alpha_and_conserves_it() {
        let mut pixels = vec![0_u8; 9 * 9 * 4];
        let center = (4 * 9 + 4) * 4;
        pixels[center..center + 4].copy_from_slice(&[255, 0, 0, 255]);
        apply(&mut pixels, 9, 9, &[FilterFunction::Blur(1.5)], 1.0);
        assert!(pixels[center + 3] < 255);
        assert!(pixels[(4 * 9 + 5) * 4 + 3] > 0);
        assert_eq!(pixels[(4 * 9 + 5) * 4], 255, "color stays red");
    }

    #[test]
    fn drop_shadow_draws_offset_copy_beneath() {
        let mut pixels = vec![0_u8; 6 * 6 * 4];
        let at = |x: usize, y: usize| (y * 6 + x) * 4;
        pixels[at(1, 1)..at(1, 1) + 4].copy_from_slice(&[255, 255, 255, 255]);
        let filter = FilterFunction::DropShadow {
            offset_x: 2.0,
            offset_y: 2.0,
            blur: 0.0,
            color: css::parse_color("blue").unwrap(),
        };
        apply(&mut pixels, 6, 6, &[filter], 1.0);
        assert_eq!(&pixels[at(1, 1)..at(1, 1) + 4], &[255, 255, 255, 255]);
        assert_eq!(&pixels[at(3, 3)..at(3, 3) + 4], &[0, 0, 255, 255]);
    }
}
