//! Pixels for the Omarchy client: PPM from `grim` to RGB, crop, downscale,
//! JPEG. Pure, so the tests run anywhere.
//!
//! Copied from `clients/linux/src/pixels.rs` (same MIT license, same repo) and
//! cut down to what this client needs: grim writes P6 PPM, so no pixel masks.

/// Frames wider than this are scaled down before encoding.
pub const MAX_FRAME_WIDTH: u32 = 1920;
pub const JPEG_QUALITY: u8 = 70;

/// An RGB image.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Result<Canvas, String> {
        if rgb.len() != width as usize * height as usize * 3 {
            return Err("image size does not match its pixels".into());
        }
        Ok(Canvas { width, height, rgb })
    }

    /// Copy `src` in at (x, y), clipping to this image.
    pub fn blit(&mut self, src: &Canvas, x: i64, y: i64) {
        for sy in 0..src.height as i64 {
            let dy = y + sy;
            if dy < 0 || dy >= self.height as i64 {
                continue;
            }
            let sx0 = (-x).max(0).min(src.width as i64);
            let sx1 = (self.width as i64 - x).max(0).min(src.width as i64);
            if sx1 <= sx0 {
                continue;
            }
            let n = (sx1 - sx0) as usize;
            let s = (sy as usize * src.width as usize + sx0 as usize) * 3;
            let d = (dy as usize * self.width as usize + (x + sx0) as usize) * 3;
            self.rgb[d..d + n * 3].copy_from_slice(&src.rgb[s..s + n * 3]);
        }
    }

    /// `[x, y, w, h]` area, clipped to the image.
    pub fn crop(&self, rect: [i64; 4]) -> Canvas {
        let x1 = rect[0].clamp(0, self.width as i64);
        let y1 = rect[1].clamp(0, self.height as i64);
        let x2 = (rect[0] + rect[2]).clamp(x1, self.width as i64);
        let y2 = (rect[1] + rect[3]).clamp(y1, self.height as i64);
        let (w, h) = ((x2 - x1) as u32, (y2 - y1) as u32);
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for y in y1..y2 {
            let start = ((y as usize * self.width as usize) + x1 as usize) * 3;
            rgb.extend_from_slice(&self.rgb[start..start + w as usize * 3]);
        }
        Canvas { width: w, height: h, rgb }
    }

    /// Box-average down by an integer factor so the width is at most `max_w`.
    pub fn fit_width(self, max_w: u32) -> Canvas {
        if self.width <= max_w || max_w == 0 {
            return self;
        }
        let k = self.width.div_ceil(max_w) as usize;
        let (w, h) = (self.width as usize / k, self.height as usize / k);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 3];
                for yy in 0..k {
                    let row = (y * k + yy) * self.width as usize;
                    for xx in 0..k {
                        let p = (row + x * k + xx) * 3;
                        for (s, v) in sum.iter_mut().zip(&self.rgb[p..p + 3]) {
                            *s += *v as u32;
                        }
                    }
                }
                let d = (y * w + x) * 3;
                for (out, s) in rgb[d..d + 3].iter_mut().zip(sum) {
                    *out = (s / (k * k) as u32) as u8;
                }
            }
        }
        Canvas {
            width: w as u32,
            height: h as u32,
            rgb,
        }
    }

    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        let (w, h) = (u16::try_from(self.width), u16::try_from(self.height));
        let (Ok(w), Ok(h)) = (w, h) else {
            return Err("frame too large for JPEG".into());
        };
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, quality)
            .encode(&self.rgb, w, h, jpeg_encoder::ColorType::Rgb)
            .map_err(|e| format!("jpeg: {e}"))?;
        Ok(out)
    }
}

/// A binary PPM (`P6`) as grim writes it: `P6\n<w> <h>\n<maxval>\n<pixels>`.
/// Comments (`#` to end of line) are allowed anywhere in the header.
pub fn parse_ppm(data: &[u8]) -> Result<Canvas, String> {
    if !data.starts_with(b"P6") {
        return Err("not a P6 PPM".into());
    }
    let mut i = 2;
    let mut nums = [0u32; 3];
    for n in &mut nums {
        loop {
            while i < data.len() && data[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < data.len() && data[i] == b'#' {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            break;
        }
        let start = i;
        while i < data.len() && data[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            return Err("short PPM header".into());
        }
        *n = std::str::from_utf8(&data[start..i])
            .map_err(|_| "bad PPM header".to_string())?
            .parse()
            .map_err(|_| "bad PPM header".to_string())?;
    }
    if i >= data.len() {
        return Err("short PPM header".into());
    }
    i += 1; // the single whitespace byte before the pixels
    let (w, h, max) = (nums[0], nums[1], nums[2]);
    if w == 0 || h == 0 || max != 255 {
        return Err(format!("unsupported PPM (width {w}, height {h}, maxval {max})"));
    }
    let need = w as usize * h as usize * 3;
    let px = data.get(i..i + need).ok_or("short PPM pixels")?;
    Canvas::new(w, h, px.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_clips_at_every_edge() {
        let px = |c: &Canvas, x: usize, y: usize| c.rgb[(y * 3 + x) * 3];
        let src = Canvas::new(2, 2, vec![1; 12]).unwrap();
        let mut dst = Canvas::new(3, 3, vec![0; 27]).unwrap();
        dst.blit(&src, 2, 2); // only (2,2) fits
        assert_eq!(px(&dst, 2, 2), 1);
        assert_eq!(px(&dst, 1, 1), 0);
        let mut dst = Canvas::new(3, 3, vec![0; 27]).unwrap();
        dst.blit(&src, -1, -1); // only (0,0) fits
        assert_eq!(px(&dst, 0, 0), 1);
        assert_eq!(px(&dst, 1, 0), 0);
    }

    #[test]
    fn parses_ppm_with_a_comment() {
        let mut d = b"P6\n# grim\n2 1\n255\n".to_vec();
        d.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let c = parse_ppm(&d).unwrap();
        assert_eq!((c.width, c.height, c.rgb.as_slice()), (2, 1, &[1, 2, 3, 4, 5, 6][..]));
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        assert!(parse_ppm(b"P5\n1 1\n255\n\0").is_err());
        assert!(parse_ppm(b"P6\n2 2\n255\n\0\0").is_err());
        assert!(parse_ppm(b"P6\n1 1\n65535\n\0\0\0\0\0\0").is_err());
    }

    #[test]
    fn crops_inside_and_outside_the_image() {
        let c = Canvas::new(4, 2, (0..24).collect()).unwrap();
        assert_eq!(c.crop([1, 0, 2, 1]).rgb, vec![3, 4, 5, 6, 7, 8]);
        // Requests past the edge are clipped, never read out of bounds.
        assert_eq!(c.crop([3, 1, 10, 10]).rgb, vec![21, 22, 23]);
        assert_eq!(c.crop([9, 9, 4, 4]).rgb, Vec::<u8>::new());
    }

    #[test]
    fn downscales_and_encodes() {
        let c = Canvas::new(4000, 2000, vec![128; 4000 * 2000 * 3]).unwrap();
        let small = c.fit_width(1920);
        assert!(small.width <= 1920 && small.height > 0);
        let jpeg = small.jpeg(JPEG_QUALITY).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    }
}
