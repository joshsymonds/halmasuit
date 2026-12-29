//! Bake the static panel into native Wayland ARGB8888. No decoder, font
//! lookup or drawing toolkit is needed in the initrd.
//! Regenerate after editing the SVG with Inter 4.1 and resvg 0.49:
//! resvg --skip-system-fonts --use-font-file /path/to/Inter.ttc prompt.svg prompt.png
use std::{env, fs, io::Cursor, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=prompt.png");
    let mut reader = png::Decoder::new(Cursor::new(include_bytes!("prompt.png")))
        .read_info()
        .expect("read embedded prompt");
    let mut bytes = vec![0; 480 * 360 * 4];
    let info = reader.next_frame(&mut bytes).expect("decode prompt");
    assert_eq!((info.width, info.height), (480, 360));
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *pixel;
        let premultiply = |c: u8| {
            u8::try_from((u16::from(c) * u16::from(a) + 127) / 255)
                .expect("premultiplied channel fits in one byte")
        };
        *pixel =
            u32::from_be_bytes([a, premultiply(r), premultiply(g), premultiply(b)]).to_ne_bytes();
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    fs::write(out.join("prompt.argb"), bytes).expect("write prompt");
}
