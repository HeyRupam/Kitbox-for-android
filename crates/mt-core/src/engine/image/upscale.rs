//! Making a picture bigger.
//!
//! Two ways, because they answer different questions and pretending one tool
//! does both would mislead.
//!
//! **Sharpen** is Lanczos resampling with an unsharp mask. It is instant, has
//! no size limit, needs no download, and invents nothing — it resamples what
//! is already there. For a photo that is slightly too small for a form, this
//! is the right answer and the AI is overkill.
//!
//! **Reconstruct** is Real-ESRGAN, which has learned what detail tends to look
//! like and puts some back. It genuinely produces more than was there, and
//! that is the point and the catch: it is *plausible* detail, not recovered
//! detail. On a face or a licence plate, plausible is not the same as true.
//!
//! # The cost, stated up front
//!
//! Measured on this machine, 16 threads: about **125 seconds per megapixel of
//! input**. A 200×230 form photo is six seconds. A 12-megapixel phone photo
//! would be twenty-five minutes, which is not a thing to let someone start by
//! accident — so the model path refuses inputs above [`MODEL_PIXEL_LIMIT`] and
//! says to crop or shrink first, and [`estimate_seconds`] lets a caller show
//! the wait before anyone commits to it.
//!
//! # Tiling
//!
//! Output is sixteen times the pixels of the input, so a whole-image pass
//! would need a tensor far larger than the picture. The work goes tile by
//! tile, each one grown by a margin that is thrown away afterwards: a model
//! does its worst work at the edge of what it can see, and without the margin
//! every tile boundary leaves a visible seam.

use image::{imageops::FilterType, DynamicImage, GenericImageView, RgbImage};
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The loaded reconstruction model.
pub struct Model {
    inner: rten::Model,
}

impl Model {
    pub fn load(bytes: Vec<u8>) -> Result<Model> {
        let inner = rten::Model::load(bytes)
            .map_err(|e| Error::invalid(format!("the upscaling model wouldn't load: {e}")))?;
        Ok(Model { inner })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Resample and sharpen. Instant, any size, invents nothing.
    #[default]
    Sharpen,
    /// Real-ESRGAN. Slow, limited in size, puts detail back.
    Reconstruct,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpscaleOptions {
    pub method: Method,
    /// How many times bigger, 2–4.
    pub scale: u32,
    /// Extra sharpening for the resampled path, 0.0–1.0.
    pub sharpen: f32,
}

impl Default for UpscaleOptions {
    fn default() -> Self {
        UpscaleOptions { method: Method::Sharpen, scale: 2, sharpen: 0.4 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpscaleReport {
    pub from: (u32, u32),
    pub to: (u32, u32),
    pub method: Method,
    /// How many passes the model made. Zero for the resampled path.
    pub tiles: u32,
    pub seconds: f32,
    pub note: String,
    pub warnings: Vec<String>,
}

/// The most input the model path will accept, in pixels.
///
/// About a megapixel. Past that the wait stops being a wait and starts being
/// a hang — on the phone this was measured on, a megapixel is a little over
/// twelve minutes, so "a hang" is not an exaggeration.
pub const MODEL_PIXEL_LIMIT: u32 = 1_100_000;

/// Side of each tile fed to the model, in input pixels.
const TILE: u32 = 128;
/// Margin grown around each tile and discarded afterwards.
const MARGIN: u32 = 16;
/// The model's fixed factor.
const MODEL_SCALE: u32 = 4;

/// Paid once per picture whatever its size: decode, tensor setup, the walk.
const SETUP_SECONDS: f32 = 1.2;

/// Cost of the model, per megapixel it is actually asked to look at.
///
/// Measured on a Galaxy S25 FE (arm64, Android 16) over four sizes from 3K to
/// 65K pixels, twice each — the two passes agreed to within a few percent, so
/// there is no warm-up hiding in the first one. With `SETUP_SECONDS` this fits
/// those four points to within 11% at the smallest and under 1% at the two
/// largest.
///
/// A slower phone will take longer, and a desktop much less: an emulated
/// x86_64 core wanted 1476 rather than 479. This is an Android app, so the
/// number describes a phone.
const SECONDS_PER_MEGAPIXEL: f32 = 479.0;

/// What the model's extra detail is and isn't.
pub const INVENTED: &str =
    "Reconstruction adds detail that was not in the picture. It is a plausible guess at what was \
     probably there, which is excellent for a portrait or a logo and misleading for anything \
     being read as evidence — a face, a plate, a serial number. Sharpen only resamples what is \
     already there.";

/// One square of work: where the tile starts, and the grown patch the model
/// is handed for it.
#[derive(Debug, Clone, Copy)]
struct Tile {
    /// Top-left of the part that will be kept.
    at: (u32, u32),
    /// The patch handed to the model: the tile plus its margins, clipped to
    /// the picture.
    patch: (u32, u32, u32, u32),
}

impl Tile {
    fn pixels(&self) -> u64 {
        let (x0, y0, x1, y1) = self.patch;
        u64::from(x1 - x0) * u64::from(y1 - y0)
    }
}

/// Every tile [`reconstruct`] will walk.
///
/// Shared with [`model_pixels`] so the estimate cannot drift away from the
/// work it is estimating: the old estimate was area times a constant, which
/// quietly disagreed with this loop in two ways at once.
fn tiles_of(w: u32, h: u32) -> Vec<Tile> {
    let mut tiles = Vec::new();
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            tiles.push(Tile {
                at: (x, y),
                patch: (
                    x.saturating_sub(MARGIN),
                    y.saturating_sub(MARGIN),
                    (x + TILE + MARGIN).min(w),
                    (y + TILE + MARGIN).min(h),
                ),
            });
            x += TILE;
        }
        y += TILE;
    }
    tiles
}

/// How many pixels the model is actually asked to look at.
///
/// Not the same as the picture's. Every tile is grown by [`MARGIN`] on each
/// side, and that margin is run through the model and then thrown away, so a
/// picture with more than one tile in it costs up to half as much again as
/// its own area: 1,557,504 pixels of work for a 1,048,576-pixel image.
fn model_pixels(w: u32, h: u32) -> u64 {
    tiles_of(w, h).iter().map(Tile::pixels).sum()
}

/// Roughly how long the model path will take on a picture this size.
///
/// Said out loud before anyone commits to the wait, so it has to be roughly
/// true. It was not: the old form was `area × 125 s/MP`, which ignored the
/// margins above and used a constant from hardware this app does not run on.
/// It promised 1.5 seconds for a 128×96 picture that takes a phone 6.7 and an
/// emulator 25.
pub fn estimate_seconds(width: u32, height: u32) -> f32 {
    SETUP_SECONDS + model_pixels(width, height) as f32 / 1_000_000.0 * SECONDS_PER_MEGAPIXEL
}

/// Enlarge `bytes`.
///
/// `model` is only needed for [`Method::Reconstruct`]; the resampled path
/// ignores it, so a caller with no model downloaded can still offer that.
pub fn upscale(
    bytes: &[u8],
    model: Option<&Model>,
    options: &UpscaleOptions,
) -> Result<(DynamicImage, UpscaleReport)> {
    if !(2..=4).contains(&options.scale) {
        return Err(Error::invalid("the scale has to be 2, 3 or 4"));
    }
    if !(0.0..=1.0).contains(&options.sharpen) {
        return Err(Error::invalid("sharpening has to be between 0 and 1"));
    }
    let source = image::load_from_memory(bytes)?;
    enlarge(&source, model, options)
}

/// The same, on an image already decoded.
pub fn enlarge(
    source: &DynamicImage,
    model: Option<&Model>,
    options: &UpscaleOptions,
) -> Result<(DynamicImage, UpscaleReport)> {
    let (w, h) = (source.width(), source.height());
    if w == 0 || h == 0 {
        return Err(Error::invalid("that image has no pixels"));
    }
    let target = (w.saturating_mul(options.scale), h.saturating_mul(options.scale));
    if target.0 > 20_000 || target.1 > 20_000 {
        return Err(Error::invalid(
            "that would come out over 20,000 pixels on a side — shrink it or use a smaller scale",
        ));
    }

    let started = std::time::Instant::now();
    let mut warnings = Vec::new();

    let (out, tiles) = match options.method {
        Method::Sharpen => (sharpen(source, target, options.sharpen), 0),
        Method::Reconstruct => {
            // Size before model: someone with a huge picture and nothing
            // downloaded is better told it is too big anyway than sent to
            // fetch 70 MB that would refuse it too.
            if w * h > MODEL_PIXEL_LIMIT {
                return Err(Error::unsupported(format!(
                    "this picture is {:.1} megapixels, and reconstruction would take about {:.0} \
                     minutes. Crop it, or shrink it below {:.1} megapixels first — or use \
                     Sharpen, which has no limit.",
                    (w as f32 * h as f32) / 1_000_000.0,
                    estimate_seconds(w, h) / 60.0,
                    MODEL_PIXEL_LIMIT as f32 / 1_000_000.0,
                )));
            }
            let model = model
                .ok_or_else(|| Error::unsupported("the upscaling model isn't downloaded yet"))?;

            let (big, tiles) = reconstruct(source, model)?;
            // The model is fixed at 4×; anything else is resampled back from
            // there, which still beats resampling from the original.
            let out = if options.scale == MODEL_SCALE {
                big
            } else {
                big.resize_exact(target.0, target.1, FilterType::Lanczos3)
            };
            (out, tiles)
        }
    };

    if options.scale == 4 && options.method == Method::Sharpen {
        warnings.push(
            "Four times is a lot to ask of resampling — it will be smooth rather than detailed. \
             Reconstruct is the one that adds detail."
                .into(),
        );
    }

    let report = UpscaleReport {
        from: (w, h),
        to: (out.width(), out.height()),
        method: options.method,
        tiles,
        seconds: started.elapsed().as_secs_f32(),
        note: INVENTED.to_string(),
        warnings,
    };
    Ok((out, report))
}

/// Lanczos, then an unsharp mask to put back the bite resampling takes out.
fn sharpen(source: &DynamicImage, target: (u32, u32), amount: f32) -> DynamicImage {
    let bigger = source.resize_exact(target.0, target.1, FilterType::Lanczos3);
    if amount <= 0.0 {
        return bigger;
    }
    // Radius scaled to the new size, so the effect looks the same whatever
    // the picture started at.
    let radius = (target.0.max(target.1) as f32 / 1000.0).clamp(0.6, 2.4);
    let threshold = 2;
    DynamicImage::ImageRgb8(image::imageops::unsharpen(
        &bigger.to_rgb8(),
        radius,
        (amount * 24.0).round() as i32 + threshold,
    ))
}

/// Run the model over the picture, tile by tile, at 4×.
fn reconstruct(source: &DynamicImage, model: &Model) -> Result<(DynamicImage, u32)> {
    let rgb = source.to_rgb8();
    let (w, h) = (rgb.width(), rgb.height());
    let mut out = RgbImage::new(w * MODEL_SCALE, h * MODEL_SCALE);
    let mut tiles = 0u32;

    // The same walk `estimate_seconds` costs, so the promise and the work
    // cannot describe different shapes.
    for tile in tiles_of(w, h) {
        let (x, y) = tile.at;
        let (x0, y0, x1, y1) = tile.patch;

        // The tile, grown by a margin that is cut off again afterwards.
        let patch = rgb.view(x0, y0, x1 - x0, y1 - y0).to_image();

        let enlarged = run(model, &patch)?;
        tiles += 1;

        // Where the useful middle of this tile sits inside the result.
        let keep_x = (x - x0) * MODEL_SCALE;
        let keep_y = (y - y0) * MODEL_SCALE;
        let keep_w = ((x + TILE).min(w) - x) * MODEL_SCALE;
        let keep_h = ((y + TILE).min(h) - y) * MODEL_SCALE;

        for ty in 0..keep_h {
            for tx in 0..keep_w {
                let px = *enlarged.get_pixel(keep_x + tx, keep_y + ty);
                out.put_pixel(x * MODEL_SCALE + tx, y * MODEL_SCALE + ty, px);
            }
        }
    }

    Ok((DynamicImage::ImageRgb8(out), tiles))
}

/// One pass of the model over one patch.
fn run(model: &Model, patch: &RgbImage) -> Result<RgbImage> {
    let (pw, ph) = (patch.width() as usize, patch.height() as usize);
    let mut input = NdTensor::zeros([1, 3, ph, pw]);
    // Plain 0..1 RGB: this model takes no mean-and-standard-deviation
    // normalisation, and giving it any produces values outside 0..1 that
    // clip to a washed-out picture.
    for y in 0..ph {
        for x in 0..pw {
            let px = patch.get_pixel(x as u32, y as u32).0;
            for c in 0..3 {
                input[[0, c, y, x]] = px[c] as f32 / 255.0;
            }
        }
    }

    let output = model
        .inner
        .run_one(input.view().into(), None)
        .map_err(|e| Error::other(format!("the model couldn't be run: {e}")))?;
    let tensor: NdTensor<f32, 4> =
        output.try_into().map_err(|_| Error::other("the model returned something unexpected"))?;

    let [_, channels, oh, ow] = tensor.shape();
    if channels < 3 {
        return Err(Error::other("the model returned a picture with no colour"));
    }
    if ow != pw * MODEL_SCALE as usize || oh != ph * MODEL_SCALE as usize {
        return Err(Error::other(format!(
            "the model enlarged {pw}×{ph} to {ow}×{oh}, which isn't the {MODEL_SCALE}× this \
             expects"
        )));
    }

    let mut out = RgbImage::new(ow as u32, oh as u32);
    for y in 0..oh {
        for x in 0..ow {
            let mut px = [0u8; 3];
            for (c, slot) in px.iter_mut().enumerate() {
                *slot = (tensor[[0, c, y, x]].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            out.put_pixel(x as u32, y as u32, image::Rgb(px));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit;

    fn small() -> DynamicImage {
        testkit::photo(60, 40)
    }

    /// One tile and no room for margins: the model sees the picture itself.
    /// More than one, and every inner edge is paid for twice.
    #[test]
    fn the_margins_are_counted_because_the_model_pays_for_them() {
        assert_eq!(model_pixels(128, 96), 128 * 96, "one tile, nothing to grow");
        assert_eq!(model_pixels(64, 48), 64 * 48);

        // 192×144 is 2×2 tiles. Columns 0..144 and 112..192, rows 0..160 and
        // 112..144, which overlap by the margins.
        assert_eq!(model_pixels(192, 144), 39_424);
        assert!(
            model_pixels(192, 144) > u64::from(192u32 * 144),
            "a picture in four tiles costs more than its own area"
        );

        // The worst of it, at the size limit.
        let ratio = model_pixels(1024, 1024) as f64 / f64::from(1024u32 * 1024);
        assert!((1.48..1.50).contains(&ratio), "half as much again, got {ratio}");
    }

    /// The numbers behind `SECONDS_PER_MEGAPIXEL`, kept where they can be
    /// checked rather than in a commit message.
    ///
    /// Measured on a Galaxy S25 FE, arm64, Android 16, through `mt-cli`, two
    /// passes per size. The estimate is allowed to be 25% out — it says
    /// "about" — but not the 16× it used to be.
    #[test]
    fn the_estimate_matches_what_a_phone_actually_took() {
        // (width, height, seconds measured)
        let measured = [(64, 48, 3.0), (128, 96, 6.65), (192, 144, 20.15), (256, 192, 32.1)];
        for (w, h, took) in measured {
            let said = estimate_seconds(w, h);
            let out_by = (said / took - 1.0).abs();
            assert!(
                out_by < 0.25,
                "{w}×{h}: said {said:.1}s, took {took:.1}s, out by {:.0}%",
                out_by * 100.0
            );
        }
    }

    /// The thing that made the old estimate useless was its shape, not just
    /// its constant: it was linear in area through the origin, so it tended
    /// to zero for a small picture that still costs seconds.
    #[test]
    fn a_tiny_picture_is_not_promised_as_instant() {
        assert!(estimate_seconds(16, 16) >= 1.0, "even one small tile is a wait worth mentioning");
    }

    #[test]
    fn sharpening_needs_no_model_and_lands_on_the_right_size() {
        // The whole point of offering this path: it works with nothing
        // downloaded, which is the state every new install is in.
        let options = UpscaleOptions { method: Method::Sharpen, scale: 3, sharpen: 0.4 };
        let (out, report) = enlarge(&small(), None, &options).unwrap();
        assert_eq!((out.width(), out.height()), (180, 120));
        assert_eq!(report.to, (180, 120));
        assert_eq!(report.from, (60, 40));
        assert_eq!(report.tiles, 0, "no model, no tiles");
    }

    #[test]
    fn sharpening_at_zero_is_plain_resampling() {
        let plain = UpscaleOptions { method: Method::Sharpen, scale: 2, sharpen: 0.0 };
        let (out, _) = enlarge(&small(), None, &plain).unwrap();
        assert_eq!((out.width(), out.height()), (120, 80));
    }

    #[test]
    fn asking_to_reconstruct_without_the_model_says_so_plainly() {
        let options = UpscaleOptions { method: Method::Reconstruct, scale: 4, sharpen: 0.0 };
        let error = enlarge(&small(), None, &options).unwrap_err().to_string();
        assert!(error.contains("isn't downloaded"), "{error}");
    }

    #[test]
    fn a_picture_too_big_to_reconstruct_is_refused_with_the_arithmetic() {
        // Refusing is kinder than a twenty-five minute wait nobody chose. The
        // message has to carry the numbers, or it is just a no.
        let big = DynamicImage::ImageRgb8(RgbImage::new(2000, 1500));
        let options = UpscaleOptions { method: Method::Reconstruct, scale: 4, sharpen: 0.0 };
        // Checked before the model is consulted, so None is enough to reach it.
        let error = enlarge(&big, None, &options).unwrap_err().to_string();
        assert!(error.contains("megapixels"), "{error}");
        assert!(error.contains("minutes"), "it should say how long: {error}");
        assert!(error.contains("Sharpen"), "it should name the way out: {error}");
    }

    /// It used to assert the estimate was proportional to the picture's area,
    /// which is exactly the assumption that made it wrong: the model is
    /// handed margins the picture does not contain, and there is a cost paid
    /// once whatever the size.
    ///
    /// Four times the area comes to 4.10 times the wait, not 4.00 — a
    /// thousand pixels needs eight tiles to cover it and two thousand needs
    /// sixteen, so the larger one wastes slightly less of its last tile and
    /// carries slightly more margin. The point is that it is near four and
    /// not on a straight line through the origin.
    #[test]
    fn the_estimate_rises_with_the_work_not_just_the_area() {
        let one = estimate_seconds(1000, 1000);
        let four = estimate_seconds(2000, 2000);
        let ratio = four / one;
        assert!((3.9..4.2).contains(&ratio), "four times the pixels, {ratio:.2} times the wait");

        // Margins and setup both make it dearer than area alone would say.
        let area_only = f32::from(1000u16) * 1000.0 / 1_000_000.0 * SECONDS_PER_MEGAPIXEL;
        assert!(one > area_only, "{one} should exceed the {area_only} area alone implies");
    }

    #[test]
    fn four_times_by_resampling_admits_what_it_is() {
        let options = UpscaleOptions { method: Method::Sharpen, scale: 4, sharpen: 0.4 };
        let (_, report) = enlarge(&small(), None, &options).unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("smooth rather than detailed")),
            "{:?}",
            report.warnings
        );

        let modest = UpscaleOptions { scale: 2, ..options };
        let (_, report) = enlarge(&small(), None, &modest).unwrap();
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }

    #[test]
    fn every_report_distinguishes_invented_detail_from_recovered_detail() {
        let (_, report) = enlarge(&small(), None, &UpscaleOptions::default()).unwrap();
        assert!(report.note.contains("plausible guess"), "{}", report.note);
        assert!(report.note.contains("evidence"), "{}", report.note);
    }

    #[test]
    fn nonsense_scales_are_refused() {
        let encoded = testkit::encode_jpeg(&small(), 90);
        for scale in [0, 1, 5, 99] {
            let options = UpscaleOptions { scale, ..Default::default() };
            assert!(upscale(&encoded, None, &options).is_err(), "scale {scale}");
        }
        let loud = UpscaleOptions { sharpen: 4.0, ..Default::default() };
        assert!(upscale(&encoded, None, &loud).is_err());
    }

    #[test]
    fn an_enormous_result_is_refused_before_the_memory_is_asked_for() {
        let wide = DynamicImage::ImageRgb8(RgbImage::new(9000, 10));
        let options = UpscaleOptions { method: Method::Sharpen, scale: 4, sharpen: 0.0 };
        let error = enlarge(&wide, None, &options).unwrap_err().to_string();
        assert!(error.contains("20,000"), "{error}");
    }

    #[test]
    fn a_broken_model_is_refused_clearly() {
        let Err(error) = Model::load(b"not a model".to_vec()) else {
            panic!("rubbish bytes are not a model");
        };
        assert!(error.to_string().contains("upscaling model"), "{error}");
    }

    #[test]
    fn the_options_cross_as_the_ui_writes_them() {
        let options: UpscaleOptions =
            serde_json::from_str(r#"{ "method": "reconstruct", "scale": 4, "sharpen": 0.4 }"#)
                .expect("options");
        assert_eq!(options.method, Method::Reconstruct);
        assert_eq!(options.scale, 4);

        let plain: UpscaleOptions =
            serde_json::from_str(r#"{ "method": "sharpen", "scale": 2, "sharpen": 0 }"#)
                .expect("options");
        assert_eq!(plain.method, Method::Sharpen);
    }

    /// The real thing, when the model is on this machine.
    ///
    /// Ignored by default: it is a 70 MB download and about six seconds of
    /// work, neither of which belongs in an ordinary test run.
    #[test]
    #[ignore = "needs the upscaling model; set KITBOX_UPSCALE_MODEL to the .onnx file"]
    fn reconstructs_without_leaving_a_seam_between_tiles() {
        let Ok(path) = std::env::var("KITBOX_UPSCALE_MODEL") else {
            panic!("set KITBOX_UPSCALE_MODEL to the model file");
        };
        let model = Model::load(std::fs::read(path).unwrap()).unwrap();

        // Wider than one tile, so the seam logic is actually exercised.
        let source = testkit::photo(200, 60);
        let options = UpscaleOptions { method: Method::Reconstruct, scale: 4, sharpen: 0.0 };
        let (out, report) = enlarge(&source, Some(&model), &options).unwrap();

        assert_eq!((out.width(), out.height()), (800, 240));
        assert!(report.tiles >= 2, "more than one tile: {report:?}");

        // A seam shows up as a column that differs far more from its
        // neighbour than the columns around it do.
        let rgb = out.to_rgb8();
        let column_gap = |x: u32| -> f32 {
            (0..rgb.height())
                .map(|y| {
                    let a = rgb.get_pixel(x, y).0;
                    let b = rgb.get_pixel(x + 1, y).0;
                    (0..3).map(|c| (a[c] as f32 - b[c] as f32).abs()).sum::<f32>()
                })
                .sum::<f32>()
                / rgb.height() as f32
        };
        let boundary = TILE * MODEL_SCALE - 1;
        let at_seam = column_gap(boundary);
        let nearby: f32 = (1..=6).map(|d| column_gap(boundary - d * 7)).sum::<f32>() / 6.0;
        assert!(
            at_seam <= nearby * 3.0 + 6.0,
            "tile boundary stands out: {at_seam} against {nearby} nearby"
        );
    }
}
