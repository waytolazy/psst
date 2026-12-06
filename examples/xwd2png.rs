//! Dev tool used by `scripts/shot.sh`: convert an X11 `xwd` dump (32 bpp
//! TrueColor, as produced by Xvfb) to PNG.
//!
//! Usage: cargo run --example xwd2png -- in.xwd out.png

use anyhow::{bail, Context, Result};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output)) = (args.next(), args.next()) else {
        bail!("usage: xwd2png <in.xwd> <out.png>");
    };
    let data = std::fs::read(&input).with_context(|| format!("reading {input}"))?;
    let img = decode(&data)?;
    img.save(&output).with_context(|| format!("writing {output}"))?;
    Ok(())
}

fn decode(d: &[u8]) -> Result<image::RgbImage> {
    if d.len() < 100 {
        bail!("file too small for an XWD header");
    }
    let field = |i: usize| u32::from_be_bytes([d[i * 4], d[i * 4 + 1], d[i * 4 + 2], d[i * 4 + 3]]) as usize;
    let (header_size, width, height) = (field(0), field(4), field(5));
    let (byte_order, bits_per_pixel, bytes_per_line, ncolors) = (field(7), field(11), field(12), field(19));
    if bits_per_pixel != 32 && bits_per_pixel != 24 {
        bail!("unsupported bits per pixel: {bits_per_pixel} (expected 24 or 32)");
    }
    let bpp = bits_per_pixel / 8;
    let offset = header_size + ncolors * 12;
    let needed = offset + bytes_per_line * height;
    if d.len() < needed || bytes_per_line < width * bpp {
        bail!("truncated XWD data");
    }
    let mut img = image::RgbImage::new(width as u32, height as u32);
    for y in 0..height {
        let row = &d[offset + y * bytes_per_line..];
        for x in 0..width {
            let p = &row[x * bpp..x * bpp + bpp];
            // LSB-first pixels are stored B,G,R(,X); MSB-first are (X,)R,G,B.
            let rgb = if byte_order == 0 { [p[2], p[1], p[0]] } else { [p[bpp - 3], p[bpp - 2], p[bpp - 1]] };
            img.put_pixel(x as u32, y as u32, image::Rgb(rgb));
        }
    }
    Ok(img)
}
