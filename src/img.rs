use std::io::Cursor;
use std::path::Path;
use std::str::FromStr;

use clap::ValueEnum;
use image::imageops::FilterType;
use image::{GrayImage, ImageFormat, Luma};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PRINT_WIDTH: usize = 384;

#[derive(Debug, Error)]
pub enum ImgError {
    #[error("failed to read image: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to decode or encode image: {0}")]
    Image(#[from] image::ImageError),
    #[error("wrong width of {actual} px; an image with width {expected} px is required for \"none\" binarization")]
    WrongWidth { actual: usize, expected: usize },
    #[error("unknown binarization algorithm: {0}")]
    UnknownAlgo(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BinarizationAlgo {
    #[default]
    FloydSteinberg,
    Atkinson,
    Halftone,
    MeanThreshold,
    None,
}

impl FromStr for BinarizationAlgo {
    type Err = ImgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "floyd-steinberg" => Ok(Self::FloydSteinberg),
            "atkinson" => Ok(Self::Atkinson),
            "halftone" => Ok(Self::Halftone),
            "mean-threshold" => Ok(Self::MeanThreshold),
            "none" => Ok(Self::None),
            other => Err(ImgError::UnknownAlgo(other.to_string())),
        }
    }
}

/// 1-bit monochrome image ready for thermal printing.
/// `pixels[y * width + x] == true` means a dark (printed) dot.
#[derive(Debug, Clone)]
pub struct BinaryImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<bool>,
}

impl BinaryImage {
    pub fn row(&self, y: usize) -> &[bool] {
        let start = y * self.width;
        &self.pixels[start..start + self.width]
    }

    /// Pack pixels MSB-first (bit 7 = leftmost pixel in each 8-pixel group).
    pub fn pack_msb(&self) -> Vec<u8> {
        let bytes_per_row = self.width.div_ceil(8);
        let mut out = vec![0u8; self.height * bytes_per_row];
        for y in 0..self.height {
            let row = self.row(y);
            let row_offset = y * bytes_per_row;
            for (x, &dark) in row.iter().enumerate() {
                if dark {
                    out[row_offset + (x / 8)] |= 1 << (7 - (x % 8));
                }
            }
        }
        out
    }

    /// Render a crisp 1-bit grayscale PNG preview (white background, black dots).
    pub fn to_preview_png(&self) -> Result<Vec<u8>, ImgError> {
        let mut gray = GrayImage::new(self.width as u32, self.height as u32);
        for y in 0..self.height {
            let row = self.row(y);
            for (x, &dark) in row.iter().enumerate() {
                gray.put_pixel(x as u32, y as u32, Luma([if dark { 0 } else { 255 }]));
            }
        }
        let mut buf = Cursor::new(Vec::new());
        gray.write_to(&mut buf, ImageFormat::Png)?;
        Ok(buf.into_inner())
    }
}

pub fn load_and_binarize_file(
    path: &Path,
    print_width: usize,
    algo: BinarizationAlgo,
) -> Result<BinaryImage, ImgError> {
    let bytes = std::fs::read(path)?;
    load_and_binarize_bytes(&bytes, print_width, algo)
}

pub fn load_and_binarize_bytes(
    bytes: &[u8],
    print_width: usize,
    algo: BinarizationAlgo,
) -> Result<BinaryImage, ImgError> {
    let dyn_img = image::load_from_memory(bytes)?;
    let gray = dyn_img.to_luma8();
    let orig_w = gray.width() as usize;
    let orig_h = gray.height() as usize;

    if algo == BinarizationAlgo::None {
        if orig_w != print_width {
            return Err(ImgError::WrongWidth {
                actual: orig_w,
                expected: print_width,
            });
        }
        let pixels = gray.as_raw().iter().map(|&p| p <= 127).collect();
        return Ok(BinaryImage {
            width: orig_w,
            height: orig_h,
            pixels,
        });
    }

    let target_h = ((orig_h as f64) * (print_width as f64 / orig_w as f64))
        .round()
        .max(1.0) as u32;
    let resized = image::imageops::resize(&gray, print_width as u32, target_h, FilterType::Triangle);
    let w = resized.width() as usize;
    let h = resized.height() as usize;
    let mut buf: Vec<f32> = resized.as_raw().iter().map(|&v| v as f32).collect();

    let (out_w, out_h, pixels) = match algo {
        BinarizationAlgo::FloydSteinberg => {
            floyd_steinberg_dither(&mut buf, w, h);
            (w, h, buf.into_iter().map(|v| v <= 127.0).collect())
        }
        BinarizationAlgo::Atkinson => {
            atkinson_dither(&mut buf, w, h);
            (w, h, buf.into_iter().map(|v| v <= 127.0).collect())
        }
        BinarizationAlgo::Halftone => {
            let (hw, hh, hbuf) = halftone_dither(&buf, w, h);
            (hw, hh, hbuf.into_iter().map(|v| v <= 127).collect())
        }
        BinarizationAlgo::MeanThreshold => {
            let mean = buf.iter().sum::<f32>() / (buf.len().max(1) as f32);
            (w, h, buf.into_iter().map(|v| v <= mean).collect())
        }
        BinarizationAlgo::None => unreachable!(),
    };

    Ok(BinaryImage {
        width: out_w,
        height: out_h,
        pixels,
    })
}

fn adjust_pixel(buf: &mut [f32], w: usize, h: usize, x: isize, y: isize, delta: f32) {
    if x < 0 || y < 0 || (x as usize) >= w || (y as usize) >= h {
        return;
    }
    let idx = (y as usize) * w + (x as usize);
    buf[idx] = (buf[idx] + delta).clamp(0.0, 255.0);
}

fn floyd_steinberg_dither(buf: &mut [f32], w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let old = buf[idx];
            let new_val = if old > 127.0 { 255.0 } else { 0.0 };
            let err = old - new_val;
            buf[idx] = new_val;

            let xi = x as isize;
            let yi = y as isize;
            adjust_pixel(buf, w, h, xi + 1, yi, err * (7.0 / 16.0));
            adjust_pixel(buf, w, h, xi - 1, yi + 1, err * (3.0 / 16.0));
            adjust_pixel(buf, w, h, xi, yi + 1, err * (5.0 / 16.0));
            adjust_pixel(buf, w, h, xi + 1, yi + 1, err * (1.0 / 16.0));
        }
    }
}

fn atkinson_dither(buf: &mut [f32], w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let old = buf[idx];
            let new_val = if old > 127.0 { 255.0 } else { 0.0 };
            let err = old - new_val;
            buf[idx] = new_val;

            let xi = x as isize;
            let yi = y as isize;
            let eighth = err / 8.0;
            adjust_pixel(buf, w, h, xi + 1, yi, eighth);
            adjust_pixel(buf, w, h, xi + 2, yi, eighth);
            adjust_pixel(buf, w, h, xi - 1, yi + 1, eighth);
            adjust_pixel(buf, w, h, xi, yi + 1, eighth);
            adjust_pixel(buf, w, h, xi + 1, yi + 1, eighth);
            adjust_pixel(buf, w, h, xi, yi + 2, eighth);
        }
    }
}

fn halftone_dither(buf: &[f32], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let side = 4usize;
    let jump = 4usize;
    let alpha = 3.0f32;

    let out_h = side * h.div_ceil(jump);
    let out_w = side * w.div_ceil(jump);
    let mut canvas = vec![255u8; out_w * out_h];

    let mut y_out = 0usize;
    let mut y = 0usize;
    while y < h {
        let mut x_out = 0usize;
        let mut x = 0usize;
        while x < w {
            let mut sum = 0.0f32;
            let mut count = 0usize;
            for sy in y..(y + jump).min(h) {
                for sx in x..(x + jump).min(w) {
                    sum += buf[sy * w + sx];
                    count += 1;
                }
            }
            let avg = if count > 0 { sum / (count as f32) } else { 255.0 };
            let intensity = 1.0 - (avg / 255.0);
            let radius = (alpha * intensity * (side as f32) / 2.0) as isize;
            if radius > 0 {
                let cx = (side / 2) as isize;
                let cy = (side / 2) as isize;
                let r2 = radius * radius;
                for dy in 0..side {
                    for dx in 0..side {
                        let ddx = dx as isize - cx;
                        let ddy = dy as isize - cy;
                        if ddx * ddx + ddy * ddy <= r2 {
                            canvas[(y_out + dy) * out_w + (x_out + dx)] = 0;
                        }
                    }
                }
            }
            x += jump;
            x_out += side;
        }
        y += jump;
        y_out += side;
    }

    (out_w, out_h, canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = GrayImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 255) / w.max(1)) as u8;
                img.put_pixel(x, y, Luma([v]));
            }
        }
        let mut cursor = Cursor::new(Vec::new());
        img.write_to(&mut cursor, ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    #[test]
    fn all_algorithms_produce_valid_images() {
        let png = sample_png(384, 64);
        for algo in [
            BinarizationAlgo::FloydSteinberg,
            BinarizationAlgo::Atkinson,
            BinarizationAlgo::Halftone,
            BinarizationAlgo::MeanThreshold,
            BinarizationAlgo::None,
        ] {
            let bin = load_and_binarize_bytes(&png, PRINT_WIDTH, algo).unwrap();
            assert_eq!(bin.width, PRINT_WIDTH);
            assert_eq!(bin.height, 64);
            assert_eq!(bin.pixels.len(), PRINT_WIDTH * 64);
            let preview = bin.to_preview_png().unwrap();
            assert!(preview.starts_with(b"\x89PNG"));
        }
    }

    #[test]
    fn none_rejects_wrong_width() {
        let png = sample_png(200, 50);
        let err = load_and_binarize_bytes(&png, PRINT_WIDTH, BinarizationAlgo::None).unwrap_err();
        assert!(matches!(err, ImgError::WrongWidth { actual: 200, expected: 384 }));
    }

    #[test]
    fn pack_msb_packs_leftmost_bit_first() {
        let bin = BinaryImage {
            width: 16,
            height: 1,
            pixels: vec![
                true, false, false, false, false, false, false, true, // 0x81
                false, true, false, true, false, true, false, true,   // 0x55
            ],
        };
        assert_eq!(bin.pack_msb(), vec![0x81, 0x55]);
    }
}
