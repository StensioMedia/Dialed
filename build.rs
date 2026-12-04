//! Embeds the app icon, version info and DPI manifest into dialed.exe.
//! The icon is generated here (pure Rust) into OUT_DIR; the .rc is a template
//! in assets/ with the Cargo version substituted in.

use std::{env, fs, path::PathBuf};

const SIZES: [u32; 5] = [16, 24, 32, 48, 256];

/// Coverage (0..=1) of the dial icon at (x, y) in a `size` x `size` box.
/// Same look as the tray icon: rounded square, white dial symbol; neutral slate.
fn pixel(size: u32, x: u32, y: u32) -> [u8; 4] {
    let s = size as f32;
    // 4x4 supersampling for smooth edges.
    let (mut bg, mut fg) = (0.0f32, 0.0f32);
    for sy in 0..4 {
        for sx in 0..4 {
            let u = (x as f32 + (sx as f32 + 0.5) / 4.0) / s - 0.5;
            let v = (y as f32 + (sy as f32 + 0.5) / 4.0) / s - 0.5;
            // Rounded square, half-size 0.5, corner radius 0.16.
            let (qx, qy) = (u.abs() - 0.34, v.abs() - 0.34);
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - 0.16;
            if d <= 0.0 {
                bg += 1.0;
                let r = (u * u + v * v).sqrt();
                let ring = (0.24..=0.34).contains(&r);
                // Notch: a pointer from the ring towards the centre, pointing up-right.
                let (ax, ay) = (std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2);
                let t = u * ax + v * ay;
                let perp = (u * ay - v * ax).abs();
                let pointer = (0.04..=0.34).contains(&t) && perp <= 0.055;
                if ring || pointer {
                    fg += 1.0;
                }
            }
        }
    }
    let alpha = bg / 16.0;
    if alpha == 0.0 {
        return [0, 0, 0, 0];
    }
    let f = fg / bg; // share of white within the covered area
    let (r, g, b) = (0x3Au8 as f32, 0x4Eu8 as f32, 0x6Eu8 as f32); // slate
    let mix = |c: f32| (c + (255.0 - c) * f).round() as u8;
    [mix(b), mix(g), mix(r), (alpha * 255.0).round() as u8] // BGRA
}

/// Encodes the icon at `n` px as an RGBA PNG (used for the 256 px entry).
fn png_bytes(n: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, n, n);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    let mut w = enc.write_header().expect("png header");
    let mut data = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let [b, g, r, a] = pixel(n, x, y);
            data.extend_from_slice(&[r, g, b, a]);
        }
    }
    w.write_image_data(&data).expect("png data");
    w.finish().expect("png finish");
    out
}

/// Builds an .ico: BMP entries for the small sizes, a PNG entry for 256 px.
fn ico_bytes() -> Vec<u8> {
    let mut images: Vec<Vec<u8>> = Vec::new();
    for &n in &SIZES {
        if n >= 256 {
            images.push(png_bytes(n));
            continue;
        }
        let mut img = Vec::new();
        for v in [40u32, n, n * 2] {
            img.extend_from_slice(&v.to_le_bytes());
        }
        img.extend_from_slice(&1u16.to_le_bytes()); // planes
        img.extend_from_slice(&32u16.to_le_bytes()); // bpp
        img.extend_from_slice(&[0u8; 24]); // compression..important colours
        for y in (0..n).rev() {
            for x in 0..n {
                img.extend_from_slice(&pixel(n, x, y));
            }
        }
        img.extend(std::iter::repeat_n(0u8, (n.div_ceil(32) * 4 * n) as usize)); // AND mask
        images.push(img);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (&n, img) in SIZES.iter().zip(&images) {
        out.push(if n >= 256 { 0 } else { n as u8 });
        out.push(if n >= 256 { 0 } else { n as u8 });
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in &images {
        out.extend_from_slice(img);
    }
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/dialed.rc");
    println!("cargo:rerun-if-changed=assets/dialed.manifest");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = out.join("dialed.ico");
    fs::write(&ico, ico_bytes()).expect("write ico");
    let fwd = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
    let rc = fs::read_to_string(manifest_dir.join("assets/dialed.rc"))
        .expect("read rc template")
        .replace("@ICO@", &fwd(ico))
        .replace("@MANIFEST@", &fwd(manifest_dir.join("assets/dialed.manifest")))
        .replace("@VERSION@", &env::var("CARGO_PKG_VERSION").unwrap())
        .replace("@MAJOR@", &env::var("CARGO_PKG_VERSION_MAJOR").unwrap())
        .replace("@MINOR@", &env::var("CARGO_PKG_VERSION_MINOR").unwrap())
        .replace("@PATCH@", &env::var("CARGO_PKG_VERSION_PATCH").unwrap());
    let rc_path = out.join("dialed.rc");
    fs::write(&rc_path, rc).expect("write rc");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_required()
        .expect("embedding resources failed (is rc.exe installed?)");
}
