use std::io::Cursor;
use std::path::Path;
use std::str::FromStr;

use clap::ValueEnum;
use image::imageops::FilterType;
use image::{GrayImage, ImageFormat, Luma};
use qrcode::{Color as QrColor, QrCode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PRINT_WIDTH: usize = 384;
/// Thermal head resolution is ~203 dpi (~8 dots per mm).
pub const DOTS_PER_MM: f32 = 8.0;

#[derive(Debug, Error)]
pub enum ImgError {
    #[error("failed to read image: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to decode or encode image: {0}")]
    Image(#[from] image::ImageError),
    #[error(
        "wrong width of {actual} px; an image with width {expected} px is required for \"none\" binarization"
    )]
    WrongWidth { actual: usize, expected: usize },
    #[error("unknown binarization algorithm: {0}")]
    UnknownAlgo(String),
    #[error("failed to encode QR code: {0}")]
    Qr(String),
    #[error("failed to encode Code 128 barcode: {0}")]
    Barcode(String),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageOptions {
    /// Brightness offset in -100..=100
    pub brightness: i32,
    /// Contrast adjustment in -100.0..=100.0
    pub contrast: f32,
    /// Gamma curve in 0.2..=3.0 (1.0 = neutral)
    pub gamma: f32,
    /// Invert black/white output
    pub invert: bool,
    /// Clockwise rotation in degrees (0, 90, 180, 270)
    pub rotate: u16,
    /// Optional normalized crop rectangle [x, y, w, h] in 0.0..=1.0
    pub crop: Option<[f32; 4]>,
    /// Extra blank lines at top (pixels)
    pub pad_top: usize,
    /// Extra blank lines at bottom (pixels)
    pub pad_bottom: usize,
    /// Draw a dashed tear/cut line at the bottom
    pub cut_line: bool,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            brightness: 0,
            contrast: 0.0,
            gamma: 1.0,
            invert: false,
            rotate: 0,
            crop: None,
            pad_top: 0,
            pad_bottom: 0,
            cut_line: false,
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
    pub fn blank(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![false; width * height],
        }
    }

    pub fn row(&self, y: usize) -> &[bool] {
        let start = y * self.width;
        &self.pixels[start..start + self.width]
    }

    pub fn set(&mut self, x: usize, y: usize, dark: bool) {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x] = dark;
        }
    }

    pub fn paper_length_mm(&self) -> f32 {
        (self.height as f32) / DOTS_PER_MM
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

    /// Apply top/bottom padding and optional dashed cut line.
    pub fn with_margins(self, pad_top: usize, pad_bottom: usize, cut_line: bool) -> Self {
        let cut_extra = if cut_line { 16 } else { 0 };
        if pad_top == 0 && pad_bottom == 0 && cut_extra == 0 {
            return self;
        }
        let new_h = pad_top + self.height + pad_bottom + cut_extra;
        let mut pixels = vec![false; self.width * new_h];
        let start = pad_top * self.width;
        pixels[start..start + self.pixels.len()].copy_from_slice(&self.pixels);

        if cut_line {
            let cy = pad_top + self.height + pad_bottom + 8;
            for x in 0..self.width {
                if (x / 8) % 2 == 0 {
                    pixels[cy * self.width + x] = true;
                }
            }
        }

        Self {
            width: self.width,
            height: new_h,
            pixels,
        }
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
    load_and_binarize_bytes_with_opts(bytes, print_width, algo, &ImageOptions::default())
}

pub fn load_and_binarize_bytes_with_opts(
    bytes: &[u8],
    print_width: usize,
    algo: BinarizationAlgo,
    opts: &ImageOptions,
) -> Result<BinaryImage, ImgError> {
    let dyn_img = image::load_from_memory(bytes)?;
    let mut gray = dyn_img.to_luma8();

    // 1. Optional crop (normalized coordinates)
    if let Some([cx, cy, cw, ch]) = opts.crop {
        let gw = gray.width() as f32;
        let gh = gray.height() as f32;
        let x0 = (cx.clamp(0.0, 0.99) * gw).round() as u32;
        let y0 = (cy.clamp(0.0, 0.99) * gh).round() as u32;
        let w = (cw.clamp(0.01, 1.0) * gw).round().max(1.0) as u32;
        let h = (ch.clamp(0.01, 1.0) * gh).round().max(1.0) as u32;
        let w = w.min(gray.width().saturating_sub(x0)).max(1);
        let h = h.min(gray.height().saturating_sub(y0)).max(1);
        gray = image::imageops::crop_imm(&gray, x0, y0, w, h).to_image();
    }

    // 2. Optional rotation
    gray = match opts.rotate % 360 {
        90 => image::imageops::rotate90(&gray),
        180 => image::imageops::rotate180(&gray),
        270 => image::imageops::rotate270(&gray),
        _ => gray,
    };

    let orig_w = gray.width() as usize;
    let orig_h = gray.height() as usize;

    let (w, h, mut buf) = if algo == BinarizationAlgo::None {
        if orig_w != print_width {
            return Err(ImgError::WrongWidth {
                actual: orig_w,
                expected: print_width,
            });
        }
        (
            orig_w,
            orig_h,
            gray.as_raw()
                .iter()
                .map(|&v| v as f32)
                .collect::<Vec<f32>>(),
        )
    } else {
        let target_h = ((orig_h as f64) * (print_width as f64 / orig_w as f64))
            .round()
            .max(1.0) as u32;
        let resized =
            image::imageops::resize(&gray, print_width as u32, target_h, FilterType::Triangle);
        let rw = resized.width() as usize;
        let rh = resized.height() as usize;
        (
            rw,
            rh,
            resized
                .as_raw()
                .iter()
                .map(|&v| v as f32)
                .collect::<Vec<f32>>(),
        )
    };

    // 3. Tone adjustments (brightness, contrast, gamma)
    apply_tone_adjustments(&mut buf, opts.brightness, opts.contrast, opts.gamma);

    let (out_w, out_h, mut pixels): (usize, usize, Vec<bool>) = match algo {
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
        BinarizationAlgo::None => (w, h, buf.into_iter().map(|v| v <= 127.0).collect()),
    };

    if opts.invert {
        for p in &mut pixels {
            *p = !*p;
        }
    }

    let img = BinaryImage {
        width: out_w,
        height: out_h,
        pixels,
    };
    Ok(img.with_margins(
        opts.pad_top.min(400),
        opts.pad_bottom.min(400),
        opts.cut_line,
    ))
}

fn apply_tone_adjustments(buf: &mut [f32], brightness: i32, contrast: f32, gamma: f32) {
    let b = (brightness.clamp(-100, 100) as f32) * 2.55;
    let c = contrast.clamp(-100.0, 100.0);
    let factor = (259.0 * (c + 255.0)) / (255.0 * (259.0 - c));
    let inv_gamma = 1.0 / gamma.clamp(0.2, 3.0);

    let need_b = brightness != 0;
    let need_c = contrast.abs() > f32::EPSILON;
    let need_g = (gamma - 1.0).abs() > 0.001;
    if !need_b && !need_c && !need_g {
        return;
    }

    for px in buf.iter_mut() {
        let mut v = *px;
        if need_b {
            v = (v + b).clamp(0.0, 255.0);
        }
        if need_c {
            v = (factor * (v - 128.0) + 128.0).clamp(0.0, 255.0);
        }
        if need_g {
            v = ((v / 255.0).powf(inv_gamma) * 255.0).clamp(0.0, 255.0);
        }
        *px = v;
    }
}

/// Generate a crisp 384x180 calibration & dithering test strip.
pub fn generate_test_pattern() -> BinaryImage {
    let w = PRINT_WIDTH;
    let h = 180usize;
    let mut img = BinaryImage::blank(w, h);

    // Outer 2px border
    for x in 0..w {
        for y in [0, 1, h - 2, h - 1] {
            img.set(x, y, true);
        }
    }
    for y in 0..h {
        for x in [0, 1, w - 2, w - 1] {
            img.set(x, y, true);
        }
    }

    // Top section (y = 8..48): checkerboard blocks of 2px, 4px, 8px
    for y in 8..48 {
        for x in 8..(w - 8) {
            let size = if x < 130 {
                2
            } else if x < 254 {
                4
            } else {
                8
            };
            let dark = ((x / size) + (y / size)) % 2 == 0;
            img.set(x, y, dark);
        }
    }

    // Middle section (y = 56..116): Floyd-Steinberg horizontal gradient ramp
    let gw = w - 16;
    let gh = 60usize;
    let mut ramp = vec![0.0f32; gw * gh];
    for y in 0..gh {
        for x in 0..gw {
            ramp[y * gw + x] = (x as f32) * 255.0 / ((gw - 1) as f32);
        }
    }
    floyd_steinberg_dither(&mut ramp, gw, gh);
    for y in 0..gh {
        for x in 0..gw {
            img.set(x + 8, y + 56, ramp[y * gw + x] <= 127.0);
        }
    }

    // Bottom section (y = 124..168): vertical 1px/2px/4px line resolution bars
    for y in 124..168 {
        for x in 8..(w - 8) {
            let period = if x < 130 {
                2
            } else if x < 254 {
                4
            } else {
                8
            };
            img.set(x, y, (x % period) < (period / 2));
        }
    }

    img.with_margins(4, 8, true)
}

/// Generate a pixel-perfect QR code centered on a 384 px wide thermal strip.
pub fn generate_qr_image(content: &str) -> Result<BinaryImage, ImgError> {
    if content.trim().is_empty() {
        return Err(ImgError::Qr("QR content cannot be empty".into()));
    }
    let code = QrCode::new(content.as_bytes()).map_err(|e| ImgError::Qr(e.to_string()))?;
    let modules = code.width();
    let quiet = 4usize;
    let total_modules = modules + quiet * 2;
    let scale = (PRINT_WIDTH / total_modules).max(1);
    let qr_px = total_modules * scale;
    let offset_x = (PRINT_WIDTH.saturating_sub(qr_px)) / 2;
    let height = qr_px;

    let mut img = BinaryImage::blank(PRINT_WIDTH, height);
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx, my)] == QrColor::Dark {
                let x0 = offset_x + (mx + quiet) * scale;
                let y0 = (my + quiet) * scale;
                for dy in 0..scale {
                    for dx in 0..scale {
                        img.set(x0 + dx, y0 + dy, true);
                    }
                }
            }
        }
    }
    Ok(img)
}

/// Code 128B encoding table (patterns for symbols 0..=106).
const CODE128_PATTERNS: [&str; 107] = [
    "212222", "222122", "222221", "121223", "121322", "131222", "122213", "122312", "132212",
    "221213", "221312", "231212", "112232", "122132", "122231", "113222", "123122", "123221",
    "223211", "221132", "221231", "213212", "223112", "312131", "311222", "321122", "321221",
    "312212", "322112", "322211", "212123", "212321", "232121", "111323", "131123", "131321",
    "112313", "132113", "132311", "211313", "231113", "231311", "112133", "112331", "132131",
    "113123", "113321", "133121", "313121", "211331", "231131", "213113", "213311", "213131",
    "311123", "311321", "331121", "312113", "312311", "332111", "314111", "221411", "431111",
    "111224", "111422", "121124", "121421", "141122", "141221", "112214", "112412", "122114",
    "122411", "142112", "142211", "241211", "221114", "413111", "241112", "134111", "111242",
    "121142", "121241", "114212", "124112", "124211", "411212", "421112", "421211", "212141",
    "214121", "412121", "111143", "111341", "131141", "114113", "114311", "411113", "411311",
    "113141", "114131", "311141", "411131", "211412", "211214", "211232", "2331112",
];

/// Generate a pixel-perfect Code 128B barcode centered on a 384 px wide thermal strip.
pub fn generate_code128_image(text: &str, bar_height: usize) -> Result<BinaryImage, ImgError> {
    if text.is_empty() {
        return Err(ImgError::Barcode("barcode text cannot be empty".into()));
    }
    let mut codes: Vec<usize> = Vec::with_capacity(text.len() + 3);
    codes.push(104); // Start Code B
    let mut checksum: usize = 104;

    for (i, ch) in text.bytes().enumerate() {
        if !(32..=126).contains(&ch) {
            return Err(ImgError::Barcode(format!(
                "unsupported character '{}' (ASCII 32..126 only)",
                ch as char
            )));
        }
        let val = (ch - 32) as usize;
        codes.push(val);
        checksum += val * (i + 1);
    }
    codes.push(checksum % 103);
    codes.push(106); // Stop

    let mut modules: Vec<bool> = Vec::new();
    for code in codes {
        let pat = CODE128_PATTERNS[code];
        let mut is_bar = true;
        for b in pat.bytes() {
            let count = (b - b'0') as usize;
            for _ in 0..count {
                modules.push(is_bar);
            }
            is_bar = !is_bar;
        }
    }

    let quiet = 10usize;
    let total_modules = modules.len() + quiet * 2;
    if total_modules > PRINT_WIDTH {
        return Err(ImgError::Barcode(
            "barcode text is too long to fit 384 px width".into(),
        ));
    }
    let scale = (PRINT_WIDTH / total_modules).max(1);
    let bc_width = total_modules * scale;
    let offset_x = (PRINT_WIDTH - bc_width) / 2;
    let pad_y = 12usize;
    let height = bar_height.clamp(40, 240) + pad_y * 2;

    let mut img = BinaryImage::blank(PRINT_WIDTH, height);
    for (m_idx, &dark) in modules.iter().enumerate() {
        if dark {
            let x0 = offset_x + (m_idx + quiet) * scale;
            for y in pad_y..(height - pad_y) {
                for dx in 0..scale {
                    img.set(x0 + dx, y, true);
                }
            }
        }
    }
    Ok(img)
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
            let avg = if count > 0 {
                sum / (count as f32)
            } else {
                255.0
            };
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
        assert!(matches!(
            err,
            ImgError::WrongWidth {
                actual: 200,
                expected: 384
            }
        ));
    }

    #[test]
    fn preprocessing_rotate_crop_invert_and_margins() {
        let png = sample_png(200, 100);
        let opts = ImageOptions {
            brightness: 10,
            contrast: 20.0,
            gamma: 1.2,
            invert: true,
            rotate: 90,
            crop: Some([0.1, 0.1, 0.8, 0.8]),
            pad_top: 10,
            pad_bottom: 12,
            cut_line: true,
        };
        let bin = load_and_binarize_bytes_with_opts(
            &png,
            PRINT_WIDTH,
            BinarizationAlgo::FloydSteinberg,
            &opts,
        )
        .unwrap();
        assert_eq!(bin.width, PRINT_WIDTH);
        assert!(bin.height > 10 + 12 + 16);
        assert!(bin.paper_length_mm() > 10.0);
    }

    #[test]
    fn qr_barcode_and_test_pattern_generate_384px() {
        let qr = generate_qr_image("https://example.com").unwrap();
        assert_eq!(qr.width, PRINT_WIDTH);
        assert!(qr.pixels.iter().any(|&p| p));

        let bc = generate_code128_image("MINIPRINTER-01", 80).unwrap();
        assert_eq!(bc.width, PRINT_WIDTH);
        assert_eq!(bc.height, 104);
        assert!(bc.pixels.iter().any(|&p| p));

        let tp = generate_test_pattern();
        assert_eq!(tp.width, PRINT_WIDTH);
        assert!(tp.pixels.iter().any(|&p| p));
    }

    #[test]
    fn pack_msb_packs_leftmost_bit_first() {
        let bin = BinaryImage {
            width: 16,
            height: 1,
            pixels: vec![
                true, false, false, false, false, false, false, true, // 0x81
                false, true, false, true, false, true, false, true, // 0x55
            ],
        };
        assert_eq!(bin.pack_msb(), vec![0x81, 0x55]);
    }
}
