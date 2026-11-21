//! The Android shell.
//!
//! This is the platform half of Kitbox: it finds the storage, caps the thread
//! pool, and will eventually hold the 73 commands the interface calls. The
//! engine (`mt-core`) and the history store (`mt-store`) arrived from the
//! Windows build unchanged and know nothing about either platform.
//!
//! At this milestone it does three things and says so in the log, because the
//! point of the first APK is not to be useful — it is to prove that the SQLite
//! and libdeflate C compiled for ARM actually run on the device, and that the
//! solver produces a correct answer there. A screenshot of a rendered page
//! proves neither.

use std::sync::Mutex;
use std::time::Instant;

use tauri::Manager;

/// What the shell resolved at startup. The paths are the whole of this app's
/// contact with the filesystem; everything else passes bytes.
pub struct AppState {
    pub store: Mutex<mt_store::Store>,
    /// Internal storage. Not a choice: `mt-store` runs SQLite in WAL mode,
    /// which needs real mmap and file locking, and neither survives on the
    /// FUSE-backed external paths or through SAF.
    pub root: std::path::PathBuf,
}

/// Bound the thread pool before anything touches it.
///
/// `rayon`'s default is one worker per core, which on a phone is the same
/// number as a laptop with a fifth of the memory. The PDF route runs
/// `par_iter` over page images, and each worker holds a decoded page, a
/// Lanczos resize and an encode buffer at once — about 25 MB for A4 at 300
/// DPI. Eight of those is 200 MB and a kill from the low-memory killer, which
/// arrives as the app simply vanishing.
///
/// This lives in the shell, not in `mt-core`: how much machine there is to
/// spend is a platform question, and the engine is not allowed to ask it.
fn cap_worker_threads() -> usize {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let threads = (cores / 2).clamp(2, 4);
    // A second call returns Err because the pool is already built. That is a
    // programming error here, not a runtime condition, but it must never take
    // the app down over something this cosmetic.
    let _ = rayon::ThreadPoolBuilder::new().num_threads(threads).build_global();
    threads
}

/// Compress a generated image to a size target, on the device, at startup.
///
/// Cheap (a 600×400 gradient, a handful of encodes) and it exercises the one
/// thing worth knowing early: the image decoder, the JPEG encoder, the
/// similarity scoring and the solver loop, all compiled for this CPU. If this
/// line is wrong in the log, nothing built on top of it is worth debugging.
fn engine_self_check() -> String {
    let started = Instant::now();

    let mut source = image::RgbImage::new(600, 400);
    for (x, y, px) in source.enumerate_pixels_mut() {
        *px = image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8]);
    }
    let mut png = Vec::new();
    if let Err(e) = image::DynamicImage::ImageRgb8(source)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    {
        return format!("FAILED to encode the test image: {e}");
    }

    let target = mt_core::SizeTarget::Range { min: 20_000, max: 50_000 };
    let opts = mt_core::engine::image::compress::CompressOptions {
        format: mt_core::engine::image::compress::OutputFormat::Jpeg,
        ..Default::default()
    };

    match mt_core::engine::image::compress::compress_to_target(
        &png,
        target,
        mt_core::Bias::Balanced,
        opts,
    ) {
        Ok(outcome) => match outcome.solved() {
            Some(s) => {
                let inside = s.size >= 20_000 && s.size <= 50_000;
                format!(
                    "engine ok: {} bytes {} the 20-50 KB window, {}, {} probes, {} ms total",
                    s.size,
                    if inside { "inside" } else { "OUTSIDE" },
                    s.knob,
                    s.probes,
                    started.elapsed().as_millis()
                )
            }
            None => format!("engine reported no solution: {outcome:?}"),
        },
        Err(e) => format!("FAILED in the solver: {e}"),
    }
}

/// What the shell found, for the log and for a diagnostics row in Settings
/// later. Worth a command of its own because on a phone there is no console
/// to ask, and "it just closed" is the usual bug report.
#[tauri::command]
fn boot_report(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, String> {
    let entries = state.store.lock().map_err(|_| "the history store is poisoned".to_string())?;
    Ok(serde_json::json!({
        "root": state.root.display().to_string(),
        "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "workers": rayon::current_num_threads(),
        "files": entries.all_files().map(|f| f.len()).unwrap_or(0),
    }))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let workers = cap_worker_threads();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            // `app_local_data_dir` is /data/data/<id>/files: private, backed by
            // real storage, survives updates, and counted against the app in
            // Settings so the user can see what the history costs them.
            let root = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&root)?;
            let store = mt_store::Store::open(&root)?;

            println!("kitbox: store at {}", root.display());
            println!("kitbox: {workers} worker threads");
            println!("kitbox: {}", engine_self_check());

            app.manage(AppState { store: Mutex::new(store), root });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![boot_report])
        .run(tauri::generate_context!())
        .expect("Kitbox could not start");
}
