//! Does "under 500 KB" actually use the 500 KB?
//!
//! Noticed on a phone: a 12 MP photo asked to come under 500 KB came back at
//! 88 KB, a sixth of what was allowed, at half resolution and quality 28. The
//! solver is documented to keep the largest output that fits, because that is
//! the best-looking one inside the window, so this is quality given away for
//! nothing.
//!
//! Nothing here is Android-specific. It lives in this crate only because
//! `mt-core` is a frozen copy and this is an investigation, not a fix.

use mt_core::engine::image::compress::{compress_to_target, CompressOptions, OutputFormat};
use mt_core::{Bias, SizeTarget};

/// Smooth gradients and soft blobs: compresses the way a photograph does,
/// unlike noise, which is pathological for JPEG and would prove nothing.
fn photograph(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    let mut seed: u64 = 7;
    let mut rnd = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as f64) / (u32::MAX as f64 / 2.0)
    };
    let blobs: Vec<(f64, f64, f64, [f64; 3])> = (0..40)
        .map(|_| {
            (rnd() * w as f64, rnd() * h as f64, 150.0 + rnd() * 900.0, [rnd(), rnd(), rnd()])
        })
        .collect();

    for (x, y, px) in img.enumerate_pixels_mut() {
        let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
        let mut c = [23.0 + 200.0 * fx, 50.0 + 180.0 * fy, 74.0 + 120.0 * (1.0 - fx)];
        for (bx, by, br, bc) in &blobs {
            let d = ((x as f64 - bx).powi(2) + (y as f64 - by).powi(2)).sqrt();
            if d < *br {
                let t = (1.0 - d / br) * 0.45;
                for i in 0..3 {
                    c[i] = c[i] * (1.0 - t) + bc[i] * 255.0 * t;
                }
            }
        }
        // Fine texture on top of the blobs. Without it the image is so smooth
        // that it encodes to 365 KB at 12 MP, far less detail than a camera
        // produces, and the solver never has to work hard. With it the source
        // lands near a megabyte, which is what a phone photo of this size is.
        let grain = ((x as f64 * 0.7).sin() * (y as f64 * 0.9).cos()
            + (x as f64 * 0.23 + y as f64 * 0.31).sin())
            * 11.0;
        *px = image::Rgb([
            (c[0] + grain).clamp(0.0, 255.0) as u8,
            (c[1] + grain).clamp(0.0, 255.0) as u8,
            (c[2] + grain).clamp(0.0, 255.0) as u8,
        ]);
    }

    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .expect("encode the source photograph");
    out
}

#[test]
fn under_a_size_should_use_most_of_what_it_was_given() {
    let source = photograph(4000, 3000);
    println!("source: {}", mt_core::format_size(source.len() as u64));
    // Half the source, which is the shape of the case seen on the phone: a
    // real reduction, not a ceiling the file already sits under. A target the
    // file already meets takes the untouched fast path and proves nothing.
    let ceiling = (source.len() as u64) / 2;

    for bias in [Bias::Balanced, Bias::KeepSharp, Bias::ShrinkPixels] {
        let outcome = compress_to_target(
            &source,
            SizeTarget::AtMost(ceiling),
            bias,
            CompressOptions { format: OutputFormat::Jpeg, ..Default::default() },
        )
        .expect("the solver should return something");

        let solved = outcome.solved().expect("a photograph can always be made smaller");
        let used = solved.size as f64 / ceiling as f64;

        println!(
            "{:?}: {} of the {} allowed ({:.0}%) via {} in {} probes",
            bias,
            mt_core::format_size(solved.size),
            mt_core::format_size(ceiling),
            used * 100.0,
            solved.knob,
            solved.probes,
        );

        assert!(solved.size <= ceiling, "{bias:?} went over the ceiling");
        assert!(
            used > 0.5,
            "{:?} used only {:.0}% of the {} allowed, so the output is far softer than it needed to be",
            bias,
            used * 100.0,
            mt_core::format_size(ceiling),
        );
    }
}
