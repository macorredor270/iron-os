//! Decodes an AVIF file: `avif FILE yuv` writes its planes to standard
//! output and `avif FILE rgba` its colours; without a second argument it
//! only tells how long it takes.

use std::io::Write;

fn main() {
    let mut args = std::env::args().skip(1);
    let data = std::fs::read(args.next().expect("a file")).expect("readable");
    let mut out = Vec::new();
    match args.next().as_deref() {
        Some("yuv") => {
            // Streams without the container work too.
            let p = if iron_image::avif::is_avif(&data) {
                iron_image::avif::raw(&data)
            } else {
                iron_image::av1::decode(&data)
            }
            .expect("decodable");
            for (i, plane) in p.planes.iter().enumerate() {
                let (sx, sy) = if i > 0 { (p.sub_x, p.sub_y) } else { (0, 0) };
                for y in 0..(p.height + sy) >> sy {
                    for v in &plane.data[y * plane.stride..][..(p.width + sx) >> sx] {
                        let bytes = v.to_le_bytes();
                        out.extend_from_slice(&bytes[..if p.depth > 8 { 2 } else { 1 }]);
                    }
                }
            }
        }
        Some(_) => out = iron_image::decode(&data).expect("decodable").rgba,
        None => {
            let start = std::time::Instant::now();
            let image = iron_image::decode(&data).expect("decodable");
            println!("{}x{} in {:?}", image.width, image.height, start.elapsed());
        }
    }
    std::io::stdout().write_all(&out).expect("writable");
}
