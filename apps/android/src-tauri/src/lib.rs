//! The Android shell.
//!
//! Thin on purpose: it owns the webview, the paths and the history database,
//! and forwards everything else to `mt-core`. Nothing here knows how
//! compression works, which is exactly why the engine came over from the
//! Windows build untouched.
//!
//! This file began as that build's `lib.rs` and had 868 lines taken out of
//! it: the Explorer right-click menu, the clipboard hotkey, the watched
//! folders and the WebView2 HTML renderer, none of which Android can hold as
//! written. What stayed is the part that was never about Windows.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use mt_core::engine::image::{CompressOptions, ImageCompressor, OutputFormat};
use mt_core::engine::pdf::{PageOp, PdfCompressOptions, PdfCompressor, PdfReport, SplitMode};
use mt_core::size::format_size;
use mt_core::{solve, Bias, FileKind, Outcome, SizeTarget};
use mt_store::{FileMeta, NewJob, Store};

/// The largest single file the engine will be handed.
///
/// Not a limit of the format or the solver: it is how much a phone can hold at
/// once. The bytes arrive as base64, are decoded into a Vec, and a decoder
/// then expands an image to roughly four bytes a pixel on top of that. 150 MB
/// of input is already several hundred megabytes live, and past that the
/// low-memory killer takes the app with no message at all.
const MOST_BYTES: usize = 150 * 1000 * 1000;

/// The most pixels an image may hold.
///
/// The ceiling the byte one cannot see. A decoded image is four bytes a
/// pixel whatever it weighed on disk, so a 108 megapixel phone photograph is
/// about 12 MB of JPEG - comfortably inside [`MOST_BYTES`] - and 432 MB the
/// instant anything opens it. Twenty-four megapixels is 96 MB decoded, which
/// a phone can hold while it works.
///
/// The interface shrinks a picture past this before it sends it, and says so.
/// This is the wall behind that, for everything arriving another way: a
/// share from Gallery, a recipe replayed on a file from disk, a batch.
const MOST_PIXELS: u64 = 24_000_000;

/// The marker that says the bytes are already on this side.
///
/// Base64 has no colon in its alphabet, so nothing that is really base64 can
/// be mistaken for one of these.
const STAGED: &str = "staged:";

/// Where [`stage_chunk`] writes, for [`Wire`] to find.
///
/// A static because serde hands a `Deserialize` no context whatsoever, and
/// this is the one place every file passes through. The alternative - a
/// `file: Option<FileRef>` beside the bytes on forty-odd request structs -
/// is forty-odd chances to miss one, and a missed one is a tool that still
/// takes the whole file in a single message.
static STAGE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The file a token names, if the token is one we could have issued.
///
/// Tokens are checked rather than trusted. They arrive from the page, which
/// is ours, but they are a filename either way and `..` in one would be a
/// path to anywhere the app can write.
fn staged_path(token: &str) -> Result<PathBuf, String> {
    let dir = STAGE_DIR.get().ok_or("nothing has been staged yet")?;
    if token.is_empty()
        || token.len() > 64
        || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("that is not a staging token".into());
    }
    Ok(dir.join(token))
}

/// Read a staged file and clear it away.
///
/// Taken rather than read: the bytes were handed over for one call, and a
/// token that could be spent twice would keep a copy of someone's document
/// in the cache until the system decided otherwise.
fn take_staged(token: &str) -> Result<Vec<u8>, String> {
    let path = staged_path(token)?;
    let size = std::fs::metadata(&path).map_err(|_| "those bytes are no longer here")?.len();
    if size as usize > MOST_BYTES {
        let _ = std::fs::remove_file(&path);
        return Err(format!(
            "that file is larger than {}, which is more than this phone can work on in one piece",
            format_size(MOST_BYTES as u64)
        ));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("those bytes could not be read: {e}"))?;
    let _ = std::fs::remove_file(&path);
    Ok(bytes)
}

/// Refuse an image too large to open, before anything tries to open it.
///
/// Only the header is read. Anything that is not a picture - a PDF, a font,
/// a file the engine will reject for its own reasons - has no dimensions to
/// find and passes straight through, which is what should happen: this is
/// about memory, not about what the file is.
fn within_reach(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes));
    let Ok(reader) = reader.with_guessed_format() else { return Ok(bytes) };
    let Ok((width, height)) = reader.into_dimensions() else { return Ok(bytes) };

    let pixels = u64::from(width) * u64::from(height);
    if pixels > MOST_PIXELS {
        return Err(format!(
            "that picture is {width} by {height} - {:.0} megapixels, and about {} once it is              opened, which is more than this phone can hold. Choose it from inside Kitbox              rather than sharing it in, and it will be made smaller first.",
            pixels as f64 / 1_000_000.0,
            format_size(pixels * 4)
        ));
    }
    Ok(bytes)
}

/// File bytes as they arrive from the interface.
///
/// serde will happily build a `Vec<u8>` from a JSON array of numbers, which is
/// what the page used to send, and on a desktop nobody notices. Measured on a
/// phone: a 12 MP photo is 6.15 MB, and as a decimal array it becomes 22.1 MB
/// of JSON - 3.59 times the picture - alive three times over at once, as a JS
/// number array, as the JSON text, and as the Vec at this end. The same bytes
/// in base64 are 8.2 MB, 1.33 times, and arrive four times faster.
///
/// An array is still accepted. The two forms are told apart by what actually
/// arrives rather than by a flag, so a caller that was missed keeps working
/// instead of failing at the tap.
#[derive(Clone, Default)]
pub struct Wire(Vec<u8>);

impl std::ops::Deref for Wire {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Wire {
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }

    /// Spelled out rather than left to Deref: `.as_slice()` on something that
    /// derefs would otherwise find str's nightly-only method of that name and
    /// fail with a message about an unstable feature, which says nothing
    /// useful about what is wrong here.
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

/// Length only. These are whole documents and photographs, and a derived
/// `Debug` would put megabytes of them into any log line that prints a
/// request - including, for redaction, the very text the tool exists to
/// remove.
impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

impl Serialize for Wire {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Wire {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Either;
        impl<'de> serde::de::Visitor<'de> for Either {
            type Value = Wire;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("base64 text, or an array of byte values")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Wire, E> {
                // Already here, handed over a piece at a time rather than in
                // one message. Every command that takes bytes gets this for
                // nothing, because every one of them takes them through here.
                if let Some(token) = text.strip_prefix(STAGED) {
                    return take_staged(token)
                        .and_then(within_reach)
                        .map(Wire)
                        .map_err(serde::de::Error::custom);
                }

                // Refused in words rather than by dying. Decoding happens in
                // one allocation, and a phone that cannot find the room kills
                // the app without a message, which reads to the person as the
                // file having broken it.
                if text.len() / 4 * 3 > MOST_BYTES {
                    return Err(serde::de::Error::custom(format!(
                        "that file is larger than {}, which is more than this phone can work on in one piece",
                        format_size(MOST_BYTES as u64)
                    )));
                }
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .map_err(|e| serde::de::Error::custom(e.to_string()))
                    .and_then(|bytes| within_reach(bytes).map_err(serde::de::Error::custom))
                    .map(Wire)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Wire, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element::<u8>()? {
                    out.push(byte);
                }
                Ok(Wire(out))
            }
        }
        d.deserialize_any(Either)
    }
}

struct AppState {
    store: Mutex<Store>,
    /// Where finished files land, as the design says: Pictures / Kitbox.
    output_dir: PathBuf,
    /// Where the OCR models live once fetched.
    model_dir: PathBuf,
    /// Where form presets are kept, as files you can edit.
    preset_dir: PathBuf,
    /// Where `Incoming.kt` leaves what another app shared, if anything has.
    incoming: PathBuf,
    /// Where `Opening.kt` leaves the tool a shortcut or the tile asked for.
    opening: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exact {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompressRequest {
    bytes: Wire,
    name: String,
    target: SizeTarget,
    bias: Bias,
    format: OutputFormat,
    strip_metadata: bool,
    #[serde(default)]
    max_dimension: Option<u32>,
    #[serde(default)]
    exact: Option<Exact>,
    /// PDF only: let the solver drop colour as a last resort.
    #[serde(default)]
    allow_grayscale: bool,
    /// PDF only: resolution floor.
    #[serde(default)]
    min_dpi: Option<u16>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompressResponse {
    status: String,
    name: String,
    original_size: u64,
    size: u64,
    knob: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f32>,
    probes: u8,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    /// Present for PDFs: the size inspector's breakdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<ReportDto>,
}

/// The size inspector, shaped for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportDto {
    pages: usize,
    total_bytes: u64,
    image_bytes: u64,
    font_bytes: u64,
    content_bytes: u64,
    metadata_bytes: u64,
    other_bytes: u64,
    kind: String,
    headline: String,
    images: Vec<ReportImageDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportImageDto {
    width: u32,
    height: u32,
    bytes: u64,
    dpi: Option<f32>,
    color_space: String,
    filter: String,
    recompressible: bool,
    skip_reason: Option<String>,
}

impl From<&PdfReport> for ReportDto {
    fn from(r: &PdfReport) -> Self {
        let mut images: Vec<ReportImageDto> = r
            .images
            .iter()
            .map(|i| ReportImageDto {
                width: i.width,
                height: i.height,
                bytes: i.bytes,
                dpi: i.dpi,
                color_space: i.color_space.clone(),
                filter: i.filter.clone(),
                recompressible: i.recompressible,
                skip_reason: i.skip_reason.clone(),
            })
            .collect();
        images.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        images.truncate(12);
        ReportDto {
            pages: r.pages,
            total_bytes: r.total_bytes,
            image_bytes: r.image_bytes,
            font_bytes: r.font_bytes,
            content_bytes: r.content_bytes,
            metadata_bytes: r.metadata_bytes,
            other_bytes: r.other_bytes,
            kind: match r.kind {
                mt_core::engine::pdf::DocKind::Scan => "scan",
                mt_core::engine::pdf::DocKind::TextWithImages => "text_with_images",
                mt_core::engine::pdf::DocKind::TextOnly => "text_only",
            }
            .into(),
            headline: r.headline(),
            images,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryEntry {
    hash: String,
    name: String,
    kind: String,
    size: u64,
    created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    pinned: bool,
    /// Which tool made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pages: Option<u32>,
    /// Fetch the picture itself with `history_thumbnail`.
    #[serde(skip_serializing_if = "Option::is_none")]
    thumb_hash: Option<String>,
    /// Whether this job can be run again on a new file, and what to call it.
    #[serde(skip_serializing_if = "Option::is_none")]
    replay: Option<recipe::Replayable>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageResponse {
    files: u64,
    bytes: u64,
    jobs: u64,
}

/// Read a PDF's byte breakdown without changing anything, so the inspector can
/// show what you're up against before you press the button.
#[tauri::command]
async fn inspect_pdf(bytes: Wire) -> Result<ReportDto, String> {
    let report = mt_core::engine::pdf::inspect(&bytes).map_err(|e| e.to_string())?;
    Ok(ReportDto::from(&report))
}

#[tauri::command]
async fn compress_file(
    state: State<'_, AppState>,
    request: CompressRequest,
) -> Result<CompressResponse, String> {
    let original_size = request.bytes.len() as u64;
    let is_pdf = FileKind::sniff(&request.bytes) == FileKind::Pdf;

    let (output_kind, outcome, report) = if is_pdf {
        let opts = PdfCompressOptions {
            strip_metadata: request.strip_metadata,
            allow_grayscale: request.allow_grayscale,
            min_dpi: request.min_dpi.unwrap_or(50),
        };
        let compressor = PdfCompressor::new(&request.bytes, opts).map_err(|e| e.to_string())?;
        let report = ReportDto::from(compressor.report());
        let outcome =
            solve(&compressor, request.target, request.bias).map_err(|e| e.to_string())?;
        (FileKind::Pdf, outcome, Some(report))
    } else {
        let opts = CompressOptions {
            format: request.format,
            strip_metadata: request.strip_metadata,
            max_dimension: request.max_dimension,
            exact_dimensions: request.exact.as_ref().map(|e| (e.width, e.height)),
        };
        let compressor = ImageCompressor::new(&request.bytes, opts).map_err(|e| e.to_string())?;
        let kind = compressor.output_kind();
        let outcome =
            solve(&compressor, request.target, request.bias).map_err(|e| e.to_string())?;
        (kind, outcome, None)
    };

    let (solved, status) = match outcome {
        Outcome::Infeasible { best_size, why, suggestions, probes, elapsed_ms, .. } => {
            return Ok(CompressResponse {
                status: "infeasible".into(),
                name: request.name,
                original_size,
                size: best_size,
                knob: String::new(),
                probes,
                elapsed_ms,
                why: Some(why),
                suggestions: Some(suggestions),
                report,
                ..Default::default()
            });
        }
        Outcome::Hit(solved) => (solved, "hit"),
        Outcome::Padded(solved) => (solved, "padded"),
    };

    let out_path = write_output(&state, &request.name, output_kind.extension(), &solved.bytes)?;

    let hash = remember(
        &state,
        Recorded {
            tool: if is_pdf { "compress-pdf" } else { "compress-image" },
            recipe: serde_json::json!({
                "tool": "compress",
                "target": request.target,
                "bias": request.bias,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(out_path.clone(), solved.bytes.as_slice())],
            summary: format!(
                "{} → {}, {}",
                format_size(original_size),
                format_size(solved.size),
                solved.knob
            ),
            duration_ms: solved.elapsed_ms as i64,
        },
    )
    .ok()
    .and_then(|hashes| hashes.into_iter().next());

    Ok(CompressResponse {
        status: status.into(),
        name: request.name,
        original_size,
        size: solved.size,
        knob: solved.knob.clone(),
        score: solved.score,
        probes: solved.probes,
        elapsed_ms: solved.elapsed_ms,
        note: solved.note.clone(),
        // A base64 PDF is no use to an <img>, and the inspector is the better
        // before/after for a document anyway.
        preview_url: (!is_pdf).then(|| data_url(output_kind, &solved.bytes)),
        output_path: Some(out_path.display().to_string()),
        hash,
        report,
        why: None,
        suggestions: None,
    })
}

/* ---------- page tools ---------- */

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PageOpResponse {
    output_path: String,
    pages_before: u32,
    pages_after: u32,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyPagesRequest {
    bytes: Wire,
    name: String,
    /// The finished document, page by page.
    ops: Vec<PageOp>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SplitRequest {
    bytes: Wire,
    name: String,
    mode: SplitMode,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeRequest {
    files: Vec<MergeInput>,
    /// Name for the combined document.
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeInput {
    bytes: Wire,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SplitPartResponse {
    output_path: String,
    pages: Vec<u32>,
    size: u64,
}

#[tauri::command]
async fn pdf_pages(bytes: Wire) -> Result<Vec<mt_core::engine::pdf::PageInfo>, String> {
    mt_core::engine::pdf::page_summaries(&bytes).map_err(|e| e.to_string())
}

/// Thumbnails as data URLs, `null` for pages that aren't a single image.
#[tauri::command]
async fn pdf_previews(bytes: Wire, max_px: u32) -> Result<Vec<Option<String>>, String> {
    let previews =
        mt_core::engine::pdf::pages::page_previews(&bytes, max_px).map_err(|e| e.to_string())?;
    Ok(previews.into_iter().map(|p| p.map(|jpeg| data_url(FileKind::Jpeg, &jpeg))).collect())
}

#[tauri::command]
async fn apply_pages(
    state: State<'_, AppState>,
    request: ApplyPagesRequest,
) -> Result<PageOpResponse, String> {
    let started = Instant::now();
    let (bytes, report) = mt_core::engine::pdf::rebuild_ops(&request.bytes, &request.ops)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "pages",
            recipe: serde_json::json!({ "tool": "pages", "ops": request.ops }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} → {} pages, {}",
                report.pages_before,
                report.pages_after,
                format_size(bytes.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(PageOpResponse {
        output_path: path.display().to_string(),
        pages_before: report.pages_before,
        pages_after: report.pages_after,
        size: bytes.len() as u64,
        note: report.note(),
    })
}

#[tauri::command]
async fn split_pdf(
    state: State<'_, AppState>,
    request: SplitRequest,
) -> Result<Vec<SplitPartResponse>, String> {
    let started = Instant::now();
    let parts =
        mt_core::engine::pdf::split(&request.bytes, &request.mode).map_err(|e| e.to_string())?;
    let stem = Path::new(&request.name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document")
        .to_string();
    let mut out = Vec::new();
    let mut written: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for part in parts {
        let name = format!("{stem}-{}.pdf", part.suffix);
        let path = write_output(&state, &name, "pdf", &part.bytes)?;
        out.push(SplitPartResponse {
            output_path: path.display().to_string(),
            pages: part.pages,
            size: part.bytes.len() as u64,
        });
        written.push((path, part.bytes));
    }

    // One job row per piece, so every file that landed on disk is findable.
    let _ = remember(
        &state,
        Recorded {
            tool: "split",
            recipe: serde_json::json!({ "tool": "split", "mode": request.mode }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: written.iter().map(|(p, b)| (p.clone(), b.as_slice())).collect(),
            summary: format!("split into {} files", written.len()),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(out)
}

#[tauri::command]
async fn merge_pdfs(
    state: State<'_, AppState>,
    request: MergeRequest,
) -> Result<PageOpResponse, String> {
    let started = Instant::now();
    let inputs: Vec<Vec<u8>> = request.files.into_iter().map(|f| f.bytes.into_vec()).collect();
    let (bytes, report) = mt_core::engine::pdf::merge(&inputs).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "merge",
            recipe: serde_json::json!({ "tool": "merge", "files": inputs.len() }),
            inputs: inputs
                .iter()
                .enumerate()
                .map(|(i, b)| (format!("part-{}.pdf", i + 1), b.as_slice()))
                .collect(),
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} files → {} pages, {}",
                inputs.len(),
                report.pages_after,
                format_size(bytes.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(PageOpResponse {
        output_path: path.display().to_string(),
        pages_before: report.pages_before,
        pages_after: report.pages_after,
        size: bytes.len() as u64,
        note: report.note(),
    })
}

/* ---------- conversion and image transforms ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToPdfRequest {
    images: Vec<MergeInput>,
    name: String,
    options: mt_core::engine::pdf::ImagesToPdfOptions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScanRequest {
    images: Vec<MergeInput>,
    name: String,
    options: mt_core::engine::image::ScanOptions,
    pdf: mt_core::engine::pdf::ImagesToPdfOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanResponse {
    output_path: String,
    pages: u32,
    flattened: u32,
    whole_frame: Vec<u32>,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanPreview {
    image: String,
    edges_found: bool,
    width: u32,
    height: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SignaturePreview {
    image: String,
    found_ink: bool,
    width: u32,
    height: u32,
    coverage: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveSignatureRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::SignatureOptions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignRequest {
    bytes: Wire,
    name: String,
    /// PNG bytes of the signature, already cut out.
    signature: Wire,
    options: mt_core::engine::pdf::SignOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SignResponse {
    output_path: String,
    pages_signed: Vec<u32>,
    placements: u32,
    size: u64,
    note: String,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedactRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::pdf::RedactOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RedactResponse {
    output_path: String,
    pages_changed: Vec<u32>,
    glyphs_removed: u32,
    images_edited: u32,
    annotations_removed: u32,
    verified: bool,
    leaks: Vec<String>,
    warnings: Vec<String>,
    note: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FillFormRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::pdf::FillOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FillFormResponse {
    output_path: String,
    filled: Vec<String>,
    unknown: Vec<String>,
    read_only: Vec<String>,
    still_required: Vec<String>,
    flattened: bool,
    warnings: Vec<String>,
    size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnnotateRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::pdf::AnnotateOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotateResponse {
    output_path: String,
    drawn: u32,
    pages_changed: Vec<u32>,
    warnings: Vec<String>,
    note: String,
    size: u64,
}

/// Where the OCR models come from, and how big they are.
///
/// Stated in one place so the screen, the consent prompt and the download all
/// agree about what is being fetched.
/// One downloadable file: where it goes, where it comes from, how big it is.
/// Name, source, size in bytes, and the SHA-256 the finished file must have.
///
/// Where those hashes come from, because it is not the same answer for all
/// five and the difference matters:
///
/// * `ultraface-320.onnx` and `realesrgan-x4.onnx` are upstream's own. The
///   git-LFS pointer in `onnx/models` and the HuggingFace API both publish a
///   SHA-256, and these are copied from them. The 70 MB one has never been
///   downloaded here; the hash did not need it to be.
/// * The two ocrs models were hashed from a download, and that download was
///   proved to be what S3 serves: its MD5 matches the ETag S3 publishes for
///   each object. So the bytes behind these hashes are S3's bytes, even
///   though S3 does not publish a SHA-256 to copy.
/// * `u2netp.onnx` has nothing. The GitHub release asset carries no digest,
///   so this hash says only "the file this project downloaded and tested",
///   which pins it from here on but is not a promise from the people who
///   published it. Worth replacing if they ever publish one.
type ModelFile = (&'static str, &'static str, u64, &'static str);

/// A tool's models, named so one download screen can serve every tool that
/// needs one.
struct ModelSet {
    id: &'static str,
    files: &'static [ModelFile],
}

/// Everything Kitbox can fetch, in one place.
///
/// These are the only two things in the app that touch the network, so they
/// are listed together rather than buried in the tool that wants them — the
/// size and the source are what the user is asked to agree to, and both come
/// from here.
const MODEL_SETS: [ModelSet; 4] = [
    ModelSet {
        id: "ocr",
        files: &[
            (
                "text-detection.onnx",
                "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
                2_499_479,
                "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
            ),
            (
                "text-recognition.onnx",
                "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
                9_713_177,
                "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
            ),
        ],
    },
    ModelSet {
        // U^2-Net, Apache 2.0. The small variant: 4.6 MB against 176 for the
        // full one, and it holds up on a subject against a background, which
        // is what this tool is for.
        id: "cutout",
        files: &[(
            "u2netp.onnx",
            "https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2netp.onnx",
            4_574_861,
            // The one hash here with nothing upstream to check it against:
            // the release asset carries no digest. See MODEL_HASHES below.
            "309c8469258dda742793dce0ebea8e6dd393174f89934733ecc8b14c76f4ddd8",
        )],
    },
    ModelSet {
        // UltraFace RFB-320, MIT. Smallest of the lot, and the fastest:
        // milliseconds a picture.
        id: "faces",
        files: &[(
            "ultraface-320.onnx",
            "https://github.com/onnx/models/raw/main/validated/vision/body_analysis/ultraface/models/version-RFB-320.onnx",
            1_270_727,
            // Upstream's own: the git-LFS pointer in onnx/models is this.
            "34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017",
        )],
    },
    ModelSet {
        // Real-ESRGAN x4. Much the largest download here, and only needed for
        // the reconstructing half of Upscale — the resampling half works with
        // nothing fetched at all.
        id: "upscale",
        files: &[(
            "realesrgan-x4.onnx",
            "https://huggingface.co/baker76/upscale-models/resolve/main/RealESRGAN_x4.onnx",
            69_879_921,
            // Upstream's own, from the HuggingFace API. This file has never
            // been downloaded here; the hash did not need it to be.
            "909822456dd538797406b4c181b9ad4b8eed7bd8778f4819bde52e507b7c6142",
        )],
    },
];

fn model_set(id: &str) -> Result<&'static ModelSet, String> {
    MODEL_SETS
        .iter()
        .find(|set| set.id == id)
        .ok_or_else(|| format!("there is no model set called '{id}'"))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelStatus {
    ready: bool,
    /// Total download in bytes, for telling the user before asking.
    bytes: u64,
    folder: String,
    sources: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OcrRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::pdf::OcrOptions,
    /// Write a searchable copy rather than just handing back the text.
    searchable: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OcrResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    pages: Vec<mt_core::engine::pdf::PageText>,
    pages_read: Vec<u32>,
    pages_with_text: Vec<u32>,
    pages_not_readable: Vec<u32>,
    words: u32,
    note: String,
    warnings: Vec<String>,
    size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CutoutRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::CutoutOptions,
    /// Hand the picture straight back instead of saving it.
    preview: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CutoutResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    image: String,
    width: u32,
    height: u32,
    coverage: f32,
    size: u64,
    note: String,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpscaleRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::UpscaleOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpscaleResponse {
    output_path: String,
    from: (u32, u32),
    to: (u32, u32),
    tiles: u32,
    seconds: f32,
    size: u64,
    preview_url: String,
    note: String,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FacesRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::BlurOptions,
    /// Hand the picture back instead of saving it.
    preview: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FacesResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    image: String,
    faces: Vec<mt_core::engine::image::Face>,
    covered: u32,
    size: u64,
    note: String,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdjustRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::AdjustOptions,
    /// Hand the picture back instead of saving it, for the live preview.
    preview: bool,
    /// Longest side to work at when previewing. Full size when saving.
    max_px: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AdjustResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    image: String,
    width: u32,
    height: u32,
    size: u64,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveRequest {
    bytes: Wire,
    name: String,
    part: mt_core::engine::pdf::Part,
    title: Option<String>,
    author: Option<String>,
    /// Report on the document without writing anything.
    check_only: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    conformant: bool,
    part: String,
    applied: Vec<String>,
    blockers: Vec<mt_core::engine::pdf::Blocker>,
    note: String,
    size: u64,
    /// Whether a colour profile was found on this machine to embed.
    profile_found: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemeRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::image::MemeOptions,
    preview: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MemeResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    image: String,
    width: u32,
    height: u32,
    top_lines: u32,
    bottom_lines: u32,
    size: u64,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckRequest {
    bytes: Wire,
    preset: mt_core::preset::Preset,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixRequest {
    bytes: Wire,
    name: String,
    preset: mt_core::preset::Preset,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FixResponse {
    size: u64,
    report: mt_core::preset::Report,
    steps: Vec<String>,
    shortfall: Option<String>,
    output_path: String,
    /// So the screen can show what it produced without reading the file back.
    preview: Option<String>,
}

/// What one file came to, sent back as soon as that file is done.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchStep {
    outcome: mt_core::batch::ItemOutcome,
    /// Where it was written, when something was written.
    path: Option<String>,
    /// How many files have been answered for so far.
    done: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchResponse {
    outcomes: Vec<mt_core::batch::ItemOutcome>,
    /// Where each produced file went, in the order they were produced.
    paths: Vec<String>,
    done: u32,
    failed: u32,
    short: u32,
    cancelled: bool,
    folder: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToImagesRequest {
    bytes: Wire,
    name: String,
    #[serde(default)]
    max_px: Option<u32>,
    quality: u8,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedPageResponse {
    page: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    width: u32,
    height: u32,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// The image transforms, shaped so one command covers four tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TransformOp {
    Resize(mt_core::engine::image::ResizeMode),
    Crop(mt_core::engine::image::Rect),
    CropAspect(f32),
    Rotate { degrees: i32, flip: mt_core::engine::image::Flip },
    Convert,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransformRequest {
    bytes: Wire,
    name: String,
    op: TransformOp,
    options: mt_core::engine::image::TransformOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransformResponse {
    output_path: String,
    size: u64,
    width: u32,
    height: u32,
    preview_url: String,
}

#[tauri::command]
async fn images_to_pdf(
    state: State<'_, AppState>,
    request: ToPdfRequest,
) -> Result<PageOpResponse, String> {
    let started = Instant::now();
    let inputs: Vec<Vec<u8>> = request.images.into_iter().map(|f| f.bytes.into_vec()).collect();
    let pages = inputs.len() as u32;
    let bytes = mt_core::engine::pdf::images_to_pdf(&inputs, &request.options)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let before: u64 = inputs.iter().map(|i| i.len() as u64).sum();
    let _ = remember(
        &state,
        Recorded {
            tool: "images-to-pdf",
            recipe: serde_json::json!({ "tool": "images-to-pdf", "options": request.options }),
            inputs: inputs
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    (format!("image-{}.{}", i + 1, FileKind::sniff(b).extension()), b.as_slice())
                })
                .collect(),
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} images → {pages} pages, {} → {}",
                inputs.len(),
                format_size(before),
                format_size(bytes.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(PageOpResponse {
        output_path: path.display().to_string(),
        pages_before: pages,
        pages_after: pages,
        size: bytes.len() as u64,
        note: None,
    })
}

#[tauri::command]
async fn pdf_to_images(
    state: State<'_, AppState>,
    request: ToImagesRequest,
) -> Result<Vec<ExportedPageResponse>, String> {
    let started = Instant::now();
    let exported =
        mt_core::engine::pdf::export_pages(&request.bytes, request.max_px, request.quality)
            .map_err(|e| e.to_string())?;
    let stem = Path::new(&request.name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document")
        .to_string();

    let mut out = Vec::new();
    let mut written: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for page in exported {
        match page.jpeg {
            Some(jpeg) => {
                let name = format!("{stem}-page-{}.jpg", page.page);
                let path = write_output(&state, &name, "jpg", &jpeg)?;
                out.push(ExportedPageResponse {
                    page: page.page,
                    output_path: Some(path.display().to_string()),
                    width: page.width,
                    height: page.height,
                    size: jpeg.len() as u64,
                    reason: None,
                });
                written.push((path, jpeg));
            }
            None => out.push(ExportedPageResponse {
                page: page.page,
                output_path: None,
                width: 0,
                height: 0,
                size: 0,
                reason: page.reason,
            }),
        }
    }

    if !written.is_empty() {
        let _ = remember(
            &state,
            Recorded {
                tool: "pdf-to-images",
                recipe: serde_json::json!({
                    "tool": "pdf-to-images",
                    "maxPx": request.max_px,
                    "quality": request.quality,
                }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: written.iter().map(|(p, b)| (p.clone(), b.as_slice())).collect(),
                summary: format!("exported {} pages as JPG", written.len()),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
    }

    Ok(out)
}

#[tauri::command]
async fn transform_image(
    state: State<'_, AppState>,
    request: TransformRequest,
) -> Result<TransformResponse, String> {
    use mt_core::engine::image as img;

    let started = Instant::now();
    let opts = request.options;
    let output = match &request.op {
        TransformOp::Resize(mode) => img::resize(&request.bytes, *mode, &opts),
        TransformOp::Crop(rect) => img::crop(&request.bytes, *rect, &opts),
        TransformOp::CropAspect(aspect) => img::crop_to_aspect(&request.bytes, *aspect, &opts),
        TransformOp::Rotate { degrees, flip } => {
            img::rotate(&request.bytes, *degrees, *flip, &opts)
        }
        TransformOp::Convert => img::convert(&request.bytes, &opts),
    }
    .map_err(|e| e.to_string())?;

    let kind = FileKind::sniff(&output);
    let (width, height) =
        image::load_from_memory(&output).map(|i| (i.width(), i.height())).unwrap_or((0, 0));
    let path = write_output(&state, &request.name, kind.extension(), &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: transform_name(&request.op),
            recipe: serde_json::json!({ "tool": "transform", "op": request.op.clone() }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: format!(
                "{} → {width}×{height}, {}",
                format_size(request.bytes.len() as u64),
                format_size(output.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(TransformResponse {
        output_path: path.display().to_string(),
        size: output.len() as u64,
        width,
        height,
        preview_url: data_url(kind, &output),
    })
}

/* ---------- watermark ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WatermarkRequest {
    bytes: Wire,
    name: String,
    /// Page selection like `1-3,7`. Absent means every page.
    #[serde(default)]
    pages: Option<String>,
    options: mt_core::engine::pdf::WatermarkOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WatermarkResponse {
    output_path: String,
    size: u64,
    pages_marked: u32,
    total_pages: u32,
}

#[tauri::command]
async fn watermark_pdf(
    state: State<'_, AppState>,
    request: WatermarkRequest,
) -> Result<WatermarkResponse, String> {
    let started = Instant::now();
    let total = mt_core::engine::pdf::page_count(&request.bytes).map_err(|e| e.to_string())?;

    let selection = match request.pages.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(spec) => Some(
            mt_core::engine::pdf::PageSelection::parse(spec, total).map_err(|e| e.to_string())?,
        ),
        None => None,
    };
    let marked = selection.as_ref().map(|s| s.pages().len() as u32).unwrap_or(total);

    let output =
        mt_core::engine::pdf::watermark(&request.bytes, selection.as_ref(), &request.options)
            .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "watermark",
            recipe: serde_json::json!({
                "tool": "watermark",
                "pages": request.pages,
                "options": request.options,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: format!("watermarked {marked} of {total} pages"),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(WatermarkResponse {
        output_path: path.display().to_string(),
        size: output.len() as u64,
        pages_marked: marked,
        total_pages: total,
    })
}

/* ---------- compare ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompareRequest {
    before: Wire,
    after: Wire,
    name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompareResponse {
    #[serde(flatten)]
    report: mt_core::engine::pdf::CompareReport,
    /// The same thing as Markdown, for reading and saving.
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
}

#[tauri::command]
async fn compare_pdfs(
    state: State<'_, AppState>,
    request: CompareRequest,
) -> Result<CompareResponse, String> {
    let started = Instant::now();
    let report = mt_core::engine::pdf::compare(&request.before, &request.after)
        .map_err(|e| e.to_string())?;
    let summary = report.summary();

    // Two identical documents produce a one-line report; writing a file for
    // that is clutter rather than a result.
    let output_path = if report.identical {
        None
    } else {
        let path = write_output(&state, &request.name, "md", summary.as_bytes())?;
        let _ = remember(
            &state,
            Recorded {
                tool: "compare",
                recipe: serde_json::json!({ "tool": "compare" }),
                inputs: vec![
                    ("before.pdf".to_string(), request.before.as_slice()),
                    ("after.pdf".to_string(), request.after.as_slice()),
                ],
                outputs: vec![(path.clone(), summary.as_bytes())],
                summary: format!(
                    "{} lines added, {} removed",
                    report.lines_added, report.lines_removed
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
        Some(path.display().to_string())
    };

    Ok(CompareResponse { report, summary, output_path })
}

/* ---------- markdown ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarkdownRequest {
    bytes: Wire,
    name: String,
    options: mt_core::engine::pdf::MarkdownOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MarkdownResponse {
    markdown: String,
    #[serde(flatten)]
    report: mt_core::engine::pdf::MarkdownReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
}

/// Clean up one photograph and hand it straight back, for the live preview.
///
/// Nothing is written and nothing is recorded: this runs on every change to a
/// setting, and history is for files the user chose to keep.
#[tauri::command]
async fn scan_preview(
    bytes: Wire,
    options: mt_core::engine::image::ScanOptions,
    max_px: u32,
) -> Result<ScanPreview, String> {
    let (image, result) =
        mt_core::engine::image::scan(&bytes, &options).map_err(|e| e.to_string())?;
    // Downscale for the screen only after the real work, so what is shown is
    // what the full-size page will look like.
    let shown = if image.width().max(image.height()) > max_px && max_px > 0 {
        image.resize(max_px, max_px, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let jpeg = mt_core::engine::image::encode::encode(&shown, FileKind::Jpeg, 82, true)
        .map_err(|e| e.to_string())?;
    Ok(ScanPreview {
        image: data_url(FileKind::Jpeg, &jpeg),
        edges_found: result.edges_found,
        width: result.width,
        height: result.height,
    })
}

#[tauri::command]
async fn scan_to_pdf(
    state: State<'_, AppState>,
    request: ScanRequest,
) -> Result<ScanResponse, String> {
    let started = Instant::now();
    let inputs: Vec<Vec<u8>> = request.images.into_iter().map(|f| f.bytes.into_vec()).collect();
    let (bytes, report) =
        mt_core::engine::image::scan_to_pdf(&inputs, &request.options, &request.pdf)
            .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "scan-to-pdf",
            recipe: serde_json::json!({
                "tool": "scan-to-pdf",
                "options": request.options,
                "pdf": request.pdf,
            }),
            inputs: inputs
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    (format!("photo-{}.{}", i + 1, FileKind::sniff(b).extension()), b.as_slice())
                })
                .collect(),
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} photographs → {} pages, {} flattened, {}",
                report.pages,
                report.pages,
                report.flattened,
                format_size(bytes.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(ScanResponse {
        output_path: path.display().to_string(),
        pages: report.pages,
        flattened: report.flattened,
        whole_frame: report.whole_frame,
        size: bytes.len() as u64,
        note: report.note,
    })
}

/// Cut a signature out of a photograph and hand it back for the preview.
///
/// Nothing is written: the strength and ink settings are meant to be fiddled
/// with, and history is for the one the user settles on.
#[tauri::command]
async fn signature_preview(
    bytes: Wire,
    options: mt_core::engine::image::SignatureOptions,
) -> Result<SignaturePreview, String> {
    let (image, report) =
        mt_core::engine::image::extract_signature(&bytes, &options).map_err(|e| e.to_string())?;
    // PNG, because the whole point is the transparency.
    let png = mt_core::engine::image::encode::encode(&image, FileKind::Png, 100, true)
        .map_err(|e| e.to_string())?;
    Ok(SignaturePreview {
        image: data_url(FileKind::Png, &png),
        found_ink: report.found_ink,
        width: report.width,
        height: report.height,
        coverage: report.coverage,
        note: report.note,
    })
}

/// Keep a cut-out signature, so it never has to be cut out again.
#[tauri::command]
async fn save_signature(
    state: State<'_, AppState>,
    request: SaveSignatureRequest,
) -> Result<TransformResponse, String> {
    let started = Instant::now();
    let (image, report) =
        mt_core::engine::image::extract_signature(&request.bytes, &request.options)
            .map_err(|e| e.to_string())?;
    if !report.found_ink {
        // A fully transparent PNG saved to the gallery would look like success
        // and be useless later.
        return Err(report
            .note
            .unwrap_or_else(|| "no pen strokes were found in that photograph".into()));
    }
    let png = mt_core::engine::image::encode::encode(&image, FileKind::Png, 100, true)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "png", &png)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "signature",
            recipe: serde_json::json!({ "tool": "signature", "options": request.options }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), png.as_slice())],
            summary: format!(
                "signature cut out, {}×{}, {}",
                report.width,
                report.height,
                format_size(png.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(TransformResponse {
        output_path: path.display().to_string(),
        width: report.width,
        height: report.height,
        size: png.len() as u64,
        // The saved signature is shown straight back, so the screen can use it
        // without reading the file it just wrote.
        preview_url: data_url(FileKind::Png, &png),
    })
}

#[tauri::command]
async fn sign_pdf(
    state: State<'_, AppState>,
    request: SignRequest,
) -> Result<SignResponse, String> {
    let started = Instant::now();
    let (bytes, report) =
        mt_core::engine::pdf::sign(&request.bytes, &request.signature, &request.options)
            .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "sign",
            // The signature image itself stays out of the recipe: it would
            // bloat every history row, and it is a signature.
            recipe: serde_json::json!({ "tool": "sign", "spots": request.options.spots }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "signed on {} page{}, {}",
                report.pages_signed.len(),
                if report.pages_signed.len() == 1 { "" } else { "s" },
                format_size(bytes.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(SignResponse {
        output_path: path.display().to_string(),
        pages_signed: report.pages_signed,
        placements: report.placements,
        size: bytes.len() as u64,
        note: report.note,
        warnings: report.warnings,
    })
}

/// Delete the targeted content and write the result.
///
/// The result is written whatever the verification says, because a half-done
/// redaction is still evidence of what was attempted and the user needs to see
/// it. But `verified` travels with it, and the screen leads with that.
#[tauri::command]
async fn redact_pdf(
    state: State<'_, AppState>,
    request: RedactRequest,
) -> Result<RedactResponse, String> {
    let started = Instant::now();
    let (bytes, report) = mt_core::engine::pdf::redact(&request.bytes, &request.options)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "redact",
            // The recipe records that text was redacted, never which text:
            // writing the secret into the history database would undo the
            // entire point of the tool.
            recipe: serde_json::json!({
                "tool": "redact",
                "targets": request.options.targets.len(),
                "drawBoxes": request.options.draw_boxes,
                "stripExtras": request.options.strip_extras,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "redacted on {} page{}, {}",
                report.pages_changed.len(),
                if report.pages_changed.len() == 1 { "" } else { "s" },
                if report.verified { "verified" } else { "NOT verified" }
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(RedactResponse {
        output_path: path.display().to_string(),
        pages_changed: report.pages_changed,
        glyphs_removed: report.glyphs_removed,
        images_edited: report.images_edited,
        annotations_removed: report.annotations_removed,
        verified: report.verified,
        leaks: report.leaks,
        warnings: report.warnings,
        note: report.note,
        size: bytes.len() as u64,
    })
}

/// What this form asks for, so the screen can build the right controls.
#[tauri::command]
async fn form_fields(bytes: Wire) -> Result<Vec<mt_core::engine::pdf::Field>, String> {
    mt_core::engine::pdf::fields(&bytes).map_err(|e| e.to_string())
}

#[tauri::command]
async fn fill_form(
    state: State<'_, AppState>,
    request: FillFormRequest,
) -> Result<FillFormResponse, String> {
    let started = Instant::now();
    let (bytes, report) =
        mt_core::engine::pdf::fill(&request.bytes, &request.options).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "fill-form",
            // Field names, never the answers: a filled form holds an address,
            // a date of birth, an account number. The history database is for
            // finding the file again, not for keeping a copy of what's in it.
            recipe: serde_json::json!({
                "tool": "fill-form",
                "fields": report.filled,
                "flatten": request.options.flatten,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} field{} filled{}",
                report.filled.len(),
                if report.filled.len() == 1 { "" } else { "s" },
                if report.flattened { ", flattened" } else { "" }
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(FillFormResponse {
        output_path: path.display().to_string(),
        filled: report.filled,
        unknown: report.unknown,
        read_only: report.read_only,
        still_required: report.still_required,
        flattened: report.flattened,
        warnings: report.warnings,
        size: bytes.len() as u64,
    })
}

#[tauri::command]
async fn annotate_pdf(
    state: State<'_, AppState>,
    request: AnnotateRequest,
) -> Result<AnnotateResponse, String> {
    let started = Instant::now();
    let (bytes, report) = mt_core::engine::pdf::annotate(&request.bytes, &request.options)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "annotate",
            // How many marks and where, not what they say: a note on a page
            // is as personal as anything else on it.
            recipe: serde_json::json!({
                "tool": "annotate",
                "marks": request.options.marks.len(),
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{} mark{} on {} page{}",
                report.drawn,
                if report.drawn == 1 { "" } else { "s" },
                report.pages_changed.len(),
                if report.pages_changed.len() == 1 { "" } else { "s" }
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(AnnotateResponse {
        output_path: path.display().to_string(),
        drawn: report.drawn,
        pages_changed: report.pages_changed,
        warnings: report.warnings,
        note: report.note,
        size: bytes.len() as u64,
    })
}

fn model_dir(state: &AppState) -> PathBuf {
    state.model_dir.clone()
}

/// Whether the OCR models are already on this machine.
#[tauri::command]
async fn models_ready(state: State<'_, AppState>, set: String) -> Result<ModelStatus, String> {
    let set = model_set(&set)?;
    let dir = model_dir(&state);
    let ready = set.files.iter().all(|(name, _, _, _)| dir.join(name).exists());
    Ok(ModelStatus {
        ready,
        bytes: set.files.iter().map(|(_, _, size, _)| size).sum(),
        folder: dir.display().to_string(),
        sources: set.files.iter().map(|(_, url, _, _)| url.to_string()).collect(),
    })
}

/// Fetch the OCR models.
///
/// Only ever called after the user has seen the size and the source and said
/// yes: this is the one thing in Kitbox that touches the network, and it would
/// be a poor joke to do it quietly in an app whose main promise is that it
/// doesn't.
#[tauri::command]
async fn fetch_models(state: State<'_, AppState>, set: String) -> Result<ModelStatus, String> {
    let chosen = model_set(&set)?;
    let dir = model_dir(&state);
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;

    for (name, url, expected, sha) in chosen.files {
        let path = dir.join(name);
        if path.exists() {
            continue;
        }
        fetch_one(name, url, *expected, sha, &path)?;
    }

    models_ready(state, set).await
}

/// How many times to pick a broken download back up before giving in.
///
/// A phone loses its connection in a lift, in a tunnel, and whenever the wifi
/// hands over to the mobile network. Seventy megabytes is long enough for all
/// three to happen, and starting again from nothing each time is how a
/// download never finishes at all.
const ATTEMPTS: u32 = 4;

/// Fetch one model file, resuming a part-finished one.
///
/// Streamed to disk rather than collected in memory first: the upscaling
/// model is 70 MB, and holding that as a `Vec` beside everything else the app
/// has open is the kind of thing Android kills a process for. Streaming also
/// makes the resume honest, because what is on disk is exactly what arrived.
fn fetch_one(
    name: &str,
    url: &str,
    expected: u64,
    expected_sha: &str,
    path: &Path,
) -> Result<(), String> {
    use std::io::Seek;

    // Beside the target rather than at it, so an interrupted download never
    // leaves a half file that looks finished.
    let partial = path.with_extension("part");

    for attempt in 1..=ATTEMPTS {
        let have = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
        if have > expected {
            // Longer than the whole file: whatever is there is not a prefix of
            // it, so keeping it would corrupt the result.
            let _ = std::fs::remove_file(&partial);
            continue;
        }
        if have == expected {
            break;
        }

        let mut request = ureq::get(url);
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }

        let outcome = (|| -> Result<u64, String> {
            let mut response = request.call().map_err(|e| format!("could not reach {url}: {e}"))?;
            let resuming = response.status().as_u16() == 206;

            // A server that ignores the range answers 200 with the whole file,
            // and appending that to what we already have would double it.
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(have > 0 && resuming)
                .truncate(!(have > 0 && resuming))
                .open(&partial)
                .map_err(|e| format!("could not write {name}: {e}"))?;
            if have > 0 && resuming {
                file.seek(std::io::SeekFrom::End(0)).map_err(|e| e.to_string())?;
            }

            std::io::copy(&mut response.body_mut().as_reader(), &mut file)
                .map_err(|e| format!("the download of {name} broke off: {e}"))
        })();

        let problem = match outcome {
            Ok(_) => {
                let now = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
                if now == expected {
                    // The right length is not the right file. Resuming trusts
                    // that what is already on disk is a prefix of what is
                    // being fetched, and a partial that is wrong at a byte it
                    // already holds survives a length check happily.
                    match sha256_of(&partial) {
                        Ok(got) if got == expected_sha => break,
                        Ok(got) => {
                            // Start the next attempt from nothing: whatever
                            // is there cannot be built on.
                            let _ = std::fs::remove_file(&partial);
                            format!(
                                "{name} downloaded as {expected} bytes but hashed to {} \
                                 instead of {expected_sha}, so it was discarded",
                                &got[..16]
                            )
                        }
                        Err(e) => e,
                    }
                } else {
                    format!("{name} stopped at {now} of {expected} bytes")
                }
            }
            Err(e) => e,
        };

        if attempt == ATTEMPTS {
            return Err(format!(
                "{problem}. What arrived is kept, so trying again carries on from there rather \
                 than starting over"
            ));
        }
    }

    // Nothing is renamed into place until it is the file the catalogue names.
    // A wrong model fails later in a confusing way - somewhere inside an ONNX
    // runtime, in a sentence about tensors - so it is caught here instead.
    let got = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
    if got != expected {
        return Err(format!("{name} came back as {got} bytes instead of {expected}"));
    }
    let sha = sha256_of(&partial)?;
    if sha != expected_sha {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("{name} is not the file it should be, so it was not kept"));
    }
    std::fs::rename(&partial, path).map_err(|e| format!("could not save {name}: {e}"))?;
    Ok(())
}

/// SHA-256 of a file, read in chunks.
///
/// In chunks because the largest model here is 70 MB and this runs on a
/// phone: reading it into memory to hash it would undo the point of
/// streaming it to disk in the first place.
fn sha256_of(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};

    let mut file = std::fs::File::open(path).map_err(|e| format!("could not read it back: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)
            .map_err(|e| format!("could not read it back: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Where a page comes from.
///
/// The same three the Windows shell takes, so one screen serves both. `File`
/// is accepted and refused with a sentence: a phone hands an app a content
/// URI rather than a path, and the screen reads a chosen file's text and
/// sends it as `Html` instead.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum HtmlSource {
    Html(String),
    File(String),
    Url(String),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageSetup {
    /// a4, letter, legal.
    size: String,
    landscape: bool,
    /// Inches, all four edges.
    margin: f64,
    backgrounds: bool,
    /// 0.1-2.0.
    scale: f64,
    header_and_footer: bool,
    settle_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlRequest {
    source: HtmlSource,
    name: String,
    setup: PageSetup,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HtmlResponse {
    output_path: String,
    pages: u32,
    source: String,
    size: u64,
    warnings: Vec<String>,
    note: String,
}

/// How big a picture of a page, and in what.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShotSetup {
    /// CSS pixels across. The finished image is this wide.
    width: u32,
    /// The whole drop, or only the first screenful.
    full_page: bool,
    /// CSS pixels tall for that screenful, and the height the page believes
    /// it has either way, which decides what a full-height element covers.
    viewport: u32,
    backgrounds: bool,
    /// 0.1-2.0.
    scale: f64,
    /// png or jpeg.
    format: String,
    /// 1-100, and ignored by PNG, which is lossless.
    quality: u32,
    settle_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShotRequest {
    source: HtmlSource,
    name: String,
    setup: ShotSetup,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShotResponse {
    output_path: String,
    width: u32,
    height: u32,
    /// How tall the whole page was, which is more than `height` when the
    /// picture hit the renderer's ceiling.
    full_height: u32,
    source: String,
    size: u64,
    warnings: Vec<String>,
    note: String,
}

/// What Kotlin hands back: a path, then `key=value` lines.
///
/// The path is a file for an image and a directory of one-page PDFs for a
/// document - see `Printing.toPdf` for why it cannot be one file.
///
/// The renderer has numbers to report as well as a path - how many pages it
/// drew against how many the page needed, the size of a picture against the
/// size of the page it came from - and every one of them is something the
/// person should see rather than have to guess at. Three integers down a
/// string beats a second JNI call for each, and beats putting a JSON writer
/// on the Kotlin side.
struct Rendered {
    path: String,
    numbers: Vec<(String, i64)>,
}

impl Rendered {
    // Only the Android build has a renderer to parse an answer from. The
    // parsing itself is plain string work, so it is tested on the host, which
    // is where the tests are actually run.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn parse(raw: &str) -> Result<Self, String> {
        let mut lines = raw.lines();
        let path = lines.next().unwrap_or("").trim().to_string();
        if path.is_empty() {
            return Err("the renderer did not say where it wrote the file".into());
        }
        let numbers = lines
            .filter_map(|line| {
                let (key, value) = line.trim().split_once('=')?;
                Some((key.to_string(), value.parse().ok()?))
            })
            .collect();
        Ok(Self { path, numbers })
    }

    /// A number the renderer reported, or 0 if it did not report it.
    ///
    /// Zero rather than an error on purpose: these are for describing what
    /// happened, and a missing count is not worth failing a render that
    /// produced a file. Each caller checks the file itself.
    fn number(&self, key: &str) -> i64 {
        self.numbers.iter().find(|(k, _)| k == key).map(|(_, v)| *v).unwrap_or(0)
    }
}

/// Markup, address, and a phrase naming where the page came from.
///
/// Both HTML tools take the same three sources and owe the same sentence for
/// the one Android cannot give them, so the refusal lives here once.
fn html_source(source: &HtmlSource) -> Result<(Option<String>, Option<String>, String), String> {
    match source {
        HtmlSource::Html(markup) => Ok((Some(markup.clone()), None, "your markup".to_string())),
        HtmlSource::Url(address) => {
            // The only part of Kitbox that fetches anything for a document.
            if !address.starts_with("http://") && !address.starts_with("https://") {
                return Err("a web address has to start with http:// or https://".into());
            }
            Ok((None, Some(address.clone()), address.clone()))
        }
        HtmlSource::File(path) => {
            // Named rather than shrugged at, so the message says which
            // file it could not open as well as why.
            Err(format!(
                "{path} cannot be opened from here: Android hands an app a content \
                 URI rather than a path. Open the file and send its text instead."
            ))
        }
    }
}

/// Page sizes in mils, which is what Android's print attributes speak.
fn page_size_mils(size: &str) -> (i32, i32) {
    match size.to_ascii_lowercase().as_str() {
        "letter" => (8_500, 11_000),
        "legal" => (8_500, 14_000),
        // A4 is 210x297mm, which is this to the nearest mil.
        _ => (8_268, 11_693),
    }
}

/// Render a web page, or markup of your own, to a PDF.
///
/// The one tool that cannot live in `mt-core`: laying out HTML means a
/// browser engine, and there is one in the app already. Android's is reached
/// through the print framework rather than a print-to-PDF call, so this goes
/// out to Kotlin.
#[tauri::command]
async fn html_to_pdf(
    state: State<'_, AppState>,
    request: HtmlRequest,
) -> Result<HtmlResponse, String> {
    let started = Instant::now();

    let (html, url, described) = html_source(&request.source)?;
    let mut warnings = Vec::new();
    warnings.push(
        "Long pages are split by height alone, so a line sitting on a page boundary is \
         cut by it rather than moved down."
            .to_string(),
    );
    if request.setup.header_and_footer {
        warnings.push(
            "Android's renderer cannot put the title and address in the margins, so that was \
             left off. The Windows version does it."
                .to_string(),
        );
    }
    if (request.setup.scale - 1.0).abs() > f64::EPSILON {
        warnings.push(
            "Scale here changes the page's layout zoom rather than scaling the finished \
             sheet, so it is close to the Windows result rather than the same."
                .to_string(),
        );
    }

    let (width, height) = page_size_mils(&request.setup.size);
    let margin = (request.setup.margin.clamp(0.0, 2.0) * 1000.0).round() as i32;
    let scale = (request.setup.scale.clamp(0.1, 2.0) * 100.0).round() as i32;

    let rendered = print_to_pdf(
        html.as_deref(),
        url.as_deref(),
        width,
        height,
        margin,
        request.setup.landscape,
        request.setup.backgrounds,
        scale,
        request.setup.settle_ms,
    )?;

    // The renderer writes one PDF per page, for the reason its own comment
    // gives, so the pages are stitched together here rather than there:
    // `mt-core` already merges PDFs and is tested at it, and the alternative
    // would be a PDF writer in Kotlin.
    let parts_dir = PathBuf::from(&rendered.path);
    let written = rendered.number("pages").max(0) as usize;
    let mut parts = Vec::with_capacity(written);
    for index in 0..written {
        let part = parts_dir.join(format!("page-{index}.pdf"));
        parts.push(
            std::fs::read(&part)
                .map_err(|e| format!("page {} could not be read back: {e}", index + 1))?,
        );
    }
    let _ = std::fs::remove_dir_all(&parts_dir);
    if parts.is_empty() {
        return Err("the renderer finished without producing a page".into());
    }
    let bytes = if parts.len() == 1 {
        parts.remove(0)
    } else {
        mt_core::engine::pdf::merge(&parts).map_err(|e| e.to_string())?.0
    };

    let pages = mt_core::engine::pdf::page_summaries(&bytes).map(|p| p.len() as u32).unwrap_or(0);

    // A long document runs out of renderer before it runs out of pages.
    // Saying so is the difference between a short document and one that lost
    // its tail: the page count below is the count in the file either way, so
    // without this the dropped part would never be mentioned anywhere.
    let wanted = rendered.number("wanted");
    if wanted > i64::from(pages) && pages > 0 {
        warnings.push(format!(
            "The document needed {wanted} sheets and this PDF holds the first {pages}. The \
             whole page has to be laid out and drawn in one go, and that is as much as \
             fits on a phone."
        ));
    }

    let path = write_output(&state, &request.name, "pdf", &bytes)?;
    let _ = remember(
        &state,
        Recorded {
            tool: "html-to-pdf",
            recipe: serde_json::json!({
                "tool": "html-to-pdf",
                "source": described,
                "setup": { "size": request.setup.size, "landscape": request.setup.landscape },
            }),
            inputs: Vec::new(),
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!("{described} -> {pages} page{}", if pages == 1 { "" } else { "s" }),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(HtmlResponse {
        output_path: path.to_string_lossy().into_owned(),
        pages,
        source: described,
        size: bytes.len() as u64,
        warnings,
        note: "Each page is a picture of the page rather than text you can select or \
               search. Android will not let an app drive its print pipeline directly, so \
               the page is painted rather than printed; the Windows version makes real text."
            .to_string(),
    })
}

/// Render a web page, or markup of your own, to one long image.
///
/// The cheaper half of the pair, and the one with nothing to apologise for: a
/// picture of a page is exactly what was asked for, so the PDF's awkwardness
/// about painted text does not arise. It shares the whole loading and layout
/// path with [`html_to_pdf`] and differs only in what it draws onto.
#[tauri::command]
async fn html_to_image(
    state: State<'_, AppState>,
    request: ShotRequest,
) -> Result<ShotResponse, String> {
    let started = Instant::now();

    let (html, url, described) = html_source(&request.source)?;
    let jpeg = request.setup.format.eq_ignore_ascii_case("jpeg")
        || request.setup.format.eq_ignore_ascii_case("jpg");
    let extension = if jpeg { "jpg" } else { "png" };

    let mut warnings = Vec::new();
    if url.is_some() {
        warnings.push(
            "Pictures a page only loads once you scroll to them will be blank: nothing \
             scrolls here, the whole page is laid out at once and drawn."
                .to_string(),
        );
    }
    if (request.setup.scale - 1.0).abs() > f64::EPSILON {
        warnings.push(
            "Scale here changes the page's layout zoom rather than scaling the finished \
             picture, so a page may reflow rather than simply grow."
                .to_string(),
        );
    }

    let scale = (request.setup.scale.clamp(0.1, 2.0) * 100.0).round() as i32;
    let rendered = render_to_image(
        html.as_deref(),
        url.as_deref(),
        request.setup.width as i32,
        request.setup.full_page,
        request.setup.viewport as i32,
        request.setup.backgrounds,
        scale,
        request.setup.settle_ms,
        if jpeg { "jpeg" } else { "png" },
        request.setup.quality as i32,
    )?;

    let bytes = std::fs::read(&rendered.path)
        .map_err(|e| format!("the rendered page could not be read back: {e}"))?;
    let _ = std::fs::remove_file(&rendered.path);

    let width = rendered.number("width").max(0) as u32;
    let height = rendered.number("height").max(0) as u32;
    let full_height = rendered.number("full").max(0) as u32;

    // A very long page is cut rather than quietly scaled to fit: a picture
    // narrower than the width that was asked for would be the more
    // surprising answer.
    if request.setup.full_page && full_height > height {
        warnings.push(format!(
            "The page is {full_height} pixels tall and this picture holds the first \
             {height}. The whole page has to be laid out and drawn in one go, and that \
             is as far as it goes on a phone."
        ));
    }

    let path = write_output(&state, &request.name, extension, &bytes)?;
    let _ = remember(
        &state,
        Recorded {
            tool: "html-to-image",
            recipe: serde_json::json!({
                "tool": "html-to-image",
                "source": described,
                "setup": {
                    "width": request.setup.width,
                    "fullPage": request.setup.full_page,
                    "format": extension,
                },
            }),
            inputs: Vec::new(),
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!("{described} -> {width}x{height}"),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(ShotResponse {
        output_path: path.to_string_lossy().into_owned(),
        width,
        height,
        full_height,
        source: described,
        size: bytes.len() as u64,
        warnings,
        note: "Drawn by the same browser engine the app itself runs in, with no sign-in \
               and no history of yours, so a page behind a login or a consent wall comes \
               out the way it looks to a stranger."
            .to_string(),
    })
}

/// The message from a pending Java exception, if there is one.
///
/// `threw` only reports that something went wrong and logs it, which is the
/// right amount for a share sheet that either opened or did not. Rendering a
/// page fails in ways worth repeating to the person - an address that would
/// not load, a render that ran out of time - so this keeps the sentence.
///
/// The exception is cleared before anything else is called on it: JNI calls
/// made while one is pending are undefined.
#[cfg(target_os = "android")]
fn thrown_message(env: &mut jni::JNIEnv<'_>) -> Option<String> {
    if !env.exception_check().unwrap_or(false) {
        return None;
    }
    let throwable = env.exception_occurred().ok()?;
    let _ = env.exception_describe();
    let _ = env.exception_clear();

    let message = env
        .call_method(&throwable, "getMessage", "()Ljava/lang/String;", &[])
        .ok()
        .and_then(|v| v.l().ok())?;
    if message.is_null() {
        return Some("the page could not be rendered".to_string());
    }
    env.get_string(&jni::objects::JString::from(message)).ok().map(|s| s.into())
}

/// Hand the page to Kotlin, which drives the print adapter.
#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
fn print_to_pdf(
    html: Option<&str>,
    url: Option<&str>,
    width: i32,
    height: i32,
    margin: i32,
    landscape: bool,
    backgrounds: bool,
    scale: i32,
    settle_ms: u64,
) -> Result<Rendered, String> {
    use jni::objects::{JObject, JValue};

    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("no Java VM: {e}"))?;
    let mut env = vm.attach_current_thread().map_err(|e| format!("no JNI thread: {e}"))?;
    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let class = kotlin_class(&mut env, &context, "com.kitbox.android.Printing")?;

    let j_html = match html {
        Some(text) => env.new_string(text).map_err(|e| e.to_string())?.into(),
        None => JObject::null(),
    };
    let j_url = match url {
        Some(text) => env.new_string(text).map_err(|e| e.to_string())?.into(),
        None => JObject::null(),
    };

    let called = env.call_static_method(
        &class,
        "toPdf",
        "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;IIIZZIJ)\
         Ljava/lang/String;",
        &[
            JValue::Object(&context),
            JValue::Object(&j_html),
            JValue::Object(&j_url),
            JValue::Int(width),
            JValue::Int(height),
            JValue::Int(margin),
            JValue::Bool(u8::from(landscape)),
            JValue::Bool(u8::from(backgrounds)),
            JValue::Int(scale),
            JValue::Long(settle_ms as i64),
        ],
    );

    if let Some(message) = thrown_message(&mut env) {
        return Err(message);
    }
    let got = called.and_then(|v| v.l()).map_err(|e| e.to_string())?;
    let raw: String =
        env.get_string(&jni::objects::JString::from(got)).map_err(|e| e.to_string())?.into();
    Rendered::parse(&raw)
}

/// Hand the page to Kotlin, which draws it into one bitmap.
#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
fn render_to_image(
    html: Option<&str>,
    url: Option<&str>,
    width: i32,
    full_page: bool,
    viewport: i32,
    backgrounds: bool,
    scale: i32,
    settle_ms: u64,
    format: &str,
    quality: i32,
) -> Result<Rendered, String> {
    use jni::objects::{JObject, JValue};

    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("no Java VM: {e}"))?;
    let mut env = vm.attach_current_thread().map_err(|e| format!("no JNI thread: {e}"))?;
    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let class = kotlin_class(&mut env, &context, "com.kitbox.android.Printing")?;

    let j_html = match html {
        Some(text) => env.new_string(text).map_err(|e| e.to_string())?.into(),
        None => JObject::null(),
    };
    let j_url = match url {
        Some(text) => env.new_string(text).map_err(|e| e.to_string())?.into(),
        None => JObject::null(),
    };
    let j_format: JObject = env.new_string(format).map_err(|e| e.to_string())?.into();

    let called = env.call_static_method(
        &class,
        "toImage",
        "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;IZIZIJ\
         Ljava/lang/String;I)Ljava/lang/String;",
        &[
            JValue::Object(&context),
            JValue::Object(&j_html),
            JValue::Object(&j_url),
            JValue::Int(width),
            JValue::Bool(u8::from(full_page)),
            JValue::Int(viewport),
            JValue::Bool(u8::from(backgrounds)),
            JValue::Int(scale),
            JValue::Long(settle_ms as i64),
            JValue::Object(&j_format),
            JValue::Int(quality),
        ],
    );

    if let Some(message) = thrown_message(&mut env) {
        return Err(message);
    }
    let got = called.and_then(|v| v.l()).map_err(|e| e.to_string())?;
    let raw: String =
        env.get_string(&jni::objects::JString::from(got)).map_err(|e| e.to_string())?.into();
    Rendered::parse(&raw)
}

#[cfg(not(target_os = "android"))]
#[allow(clippy::too_many_arguments)]
fn print_to_pdf(
    _html: Option<&str>,
    _url: Option<&str>,
    _width: i32,
    _height: i32,
    _margin: i32,
    _landscape: bool,
    _backgrounds: bool,
    _scale: i32,
    _settle_ms: u64,
) -> Result<Rendered, String> {
    Err("rendering a page needs Android's print framework".into())
}

#[cfg(not(target_os = "android"))]
#[allow(clippy::too_many_arguments)]
fn render_to_image(
    _html: Option<&str>,
    _url: Option<&str>,
    _width: i32,
    _full_page: bool,
    _viewport: i32,
    _backgrounds: bool,
    _scale: i32,
    _settle_ms: u64,
    _format: &str,
    _quality: i32,
) -> Result<Rendered, String> {
    Err("rendering a page needs Android's browser engine".into())
}

/// What the connection would cost to use.
///
/// Seventy megabytes is nothing over wifi and a real amount of somebody's
/// allowance over mobile data, so the screen that offers the download says
/// which one this is before the button is pressed rather than after.
#[tauri::command]
async fn network_cost() -> Result<String, String> {
    Ok(network_kind())
}

#[cfg(target_os = "android")]
fn network_kind() -> String {
    use jni::objects::{JObject, JValue};

    let answer = (|| -> Result<String, String> {
        let ctx = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
            .map_err(|e| format!("no Java VM: {e}"))?;
        let mut env = vm.attach_current_thread().map_err(|e| format!("no JNI thread: {e}"))?;
        let context = unsafe { JObject::from_raw(ctx.context().cast()) };
        let class = kotlin_class(&mut env, &context, "com.kitbox.android.Network")?;

        let called = env.call_static_method(
            &class,
            "cost",
            "(Landroid/content/Context;)Ljava/lang/String;",
            &[JValue::Object(&context)],
        );
        if threw(&mut env) {
            return Err("the connection could not be read".into());
        }
        let got = called.and_then(|v| v.l()).map_err(|e| e.to_string())?;
        let text: String =
            env.get_string(&jni::objects::JString::from(got)).map_err(|e| e.to_string())?.into();
        Ok(text)
    })();

    // Unknown rather than an error: not knowing what the connection costs is
    // a reason to say nothing about it, not to refuse the download.
    answer.unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(not(target_os = "android"))]
fn network_kind() -> String {
    "unknown".to_string()
}

#[tauri::command]
async fn ocr_pdf(state: State<'_, AppState>, request: OcrRequest) -> Result<OcrResponse, String> {
    let started = Instant::now();
    let dir = model_dir(&state);

    let mut bytes = Vec::new();
    for (name, _, _, _) in model_set("ocr")?.files {
        bytes.push(
            std::fs::read(dir.join(name))
                .map_err(|_| "the OCR models aren't downloaded yet".to_string())?,
        );
    }
    let mut parts = bytes.into_iter();
    let models = mt_core::engine::pdf::OcrModels::load(
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;

    if request.searchable {
        let (out, report) =
            mt_core::engine::pdf::searchable(&request.bytes, &models, &request.options)
                .map_err(|e| e.to_string())?;
        let path = write_output(&state, &request.name, "pdf", &out)?;

        let _ = remember(
            &state,
            Recorded {
                tool: "ocr",
                recipe: serde_json::json!({ "tool": "ocr", "options": request.options }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: vec![(path.clone(), out.as_slice())],
                summary: format!(
                    "{} words read on {} page{}",
                    report.words,
                    report.pages_read.len(),
                    if report.pages_read.len() == 1 { "" } else { "s" }
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );

        Ok(OcrResponse {
            output_path: Some(path.display().to_string()),
            pages: Vec::new(),
            pages_read: report.pages_read,
            pages_with_text: report.pages_with_text,
            pages_not_readable: report.pages_not_readable,
            words: report.words,
            note: report.note,
            warnings: report.warnings,
            size: out.len() as u64,
        })
    } else {
        let (pages, report) =
            mt_core::engine::pdf::ocr_read(&request.bytes, &models, &request.options)
                .map_err(|e| e.to_string())?;
        Ok(OcrResponse {
            output_path: None,
            pages,
            pages_read: report.pages_read,
            pages_with_text: report.pages_with_text,
            pages_not_readable: report.pages_not_readable,
            words: report.words,
            note: report.note,
            warnings: report.warnings,
            size: 0,
        })
    }
}

#[tauri::command]
async fn remove_background(
    state: State<'_, AppState>,
    request: CutoutRequest,
) -> Result<CutoutResponse, String> {
    let started = Instant::now();
    let dir = model_dir(&state);
    let (name, _, _, _) = model_set("cutout")?.files[0];
    let model = mt_core::engine::image::CutoutModel::load(
        std::fs::read(dir.join(name))
            .map_err(|_| "the background-removal model isn't downloaded yet".to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let (image, report) =
        mt_core::engine::image::remove_background(&request.bytes, &model, &request.options)
            .map_err(|e| e.to_string())?;

    // PNG whatever the source was: a cutout with no backdrop has alpha, and a
    // JPEG would throw it away without saying so.
    let png = mt_core::engine::image::encode::encode(&image, FileKind::Png, 100, true)
        .map_err(|e| e.to_string())?;

    let output_path = if request.preview {
        None
    } else {
        let path = write_output(&state, &request.name, "png", &png)?;
        let _ = remember(
            &state,
            Recorded {
                tool: "remove-background",
                recipe: serde_json::json!({
                    "tool": "remove-background",
                    "options": request.options,
                }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: vec![(path.clone(), png.as_slice())],
                summary: format!(
                    "background removed, {}×{}, {}",
                    report.width,
                    report.height,
                    format_size(png.len() as u64)
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
        Some(path.display().to_string())
    };

    Ok(CutoutResponse {
        output_path,
        image: data_url(FileKind::Png, &png),
        width: report.width,
        height: report.height,
        coverage: report.coverage,
        size: png.len() as u64,
        note: report.note,
        warnings: report.warnings,
    })
}

/// Roughly how long reconstructing this picture would take, so the screen can
/// say before anyone commits to it.
#[tauri::command]
async fn upscale_estimate(width: u32, height: u32) -> Result<f32, String> {
    Ok(mt_core::engine::image::estimate_seconds(width, height))
}

#[tauri::command]
async fn upscale_image(
    state: State<'_, AppState>,
    request: UpscaleRequest,
) -> Result<UpscaleResponse, String> {
    let started = Instant::now();

    // Only loaded when it is actually needed: the resampling path works with
    // nothing downloaded, and reading 70 MB to do it would be absurd.
    let model = if request.options.method == mt_core::engine::image::UpscaleMethod::Reconstruct {
        let dir = model_dir(&state);
        let (name, _, _, _) = model_set("upscale")?.files[0];
        Some(
            mt_core::engine::image::UpscaleModel::load(
                std::fs::read(dir.join(name))
                    .map_err(|_| "the upscaling model isn't downloaded yet".to_string())?,
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let (image, report) =
        mt_core::engine::image::upscale(&request.bytes, model.as_ref(), &request.options)
            .map_err(|e| e.to_string())?;

    let kind = FileKind::sniff(&request.bytes);
    let kind = if kind == FileKind::Png { FileKind::Png } else { FileKind::Jpeg };
    let encoded = mt_core::engine::image::encode::encode(&image, kind, 92, true)
        .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, kind.extension(), &encoded)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "upscale",
            recipe: serde_json::json!({ "tool": "upscale", "options": request.options }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), encoded.as_slice())],
            summary: format!(
                "{}×{} → {}×{}, {}",
                report.from.0,
                report.from.1,
                report.to.0,
                report.to.1,
                format_size(encoded.len() as u64)
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(UpscaleResponse {
        output_path: path.display().to_string(),
        from: report.from,
        to: report.to,
        tiles: report.tiles,
        seconds: report.seconds,
        size: encoded.len() as u64,
        preview_url: data_url(kind, &encoded),
        note: report.note,
        warnings: report.warnings,
    })
}

#[tauri::command]
async fn blur_faces(
    state: State<'_, AppState>,
    request: FacesRequest,
) -> Result<FacesResponse, String> {
    let started = Instant::now();
    let dir = model_dir(&state);
    let (name, _, _, _) = model_set("faces")?.files[0];
    let model = mt_core::engine::image::FaceModel::load(
        std::fs::read(dir.join(name))
            .map_err(|_| "the face-detection model isn't downloaded yet".to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let (image, report) =
        mt_core::engine::image::blur_faces(&request.bytes, &model, &request.options)
            .map_err(|e| e.to_string())?;

    let kind = if FileKind::sniff(&request.bytes) == FileKind::Png {
        FileKind::Png
    } else {
        FileKind::Jpeg
    };
    let encoded = mt_core::engine::image::encode::encode(&image, kind, 92, true)
        .map_err(|e| e.to_string())?;

    let output_path = if request.preview {
        None
    } else {
        let path = write_output(&state, &request.name, kind.extension(), &encoded)?;
        let _ = remember(
            &state,
            Recorded {
                tool: "blur-faces",
                // How many and how they were covered, never where: the
                // coordinates of a face in someone's photo are the one thing
                // this tool exists to protect.
                recipe: serde_json::json!({
                    "tool": "blur-faces",
                    "cover": request.options.cover,
                    "faces": report.covered,
                }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: vec![(path.clone(), encoded.as_slice())],
                summary: format!(
                    "{} face{} covered, {}",
                    report.covered,
                    if report.covered == 1 { "" } else { "s" },
                    format_size(encoded.len() as u64)
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
        Some(path.display().to_string())
    };

    Ok(FacesResponse {
        output_path,
        image: data_url(kind, &encoded),
        faces: report.faces,
        covered: report.covered,
        size: encoded.len() as u64,
        note: report.note,
        warnings: report.warnings,
    })
}

#[tauri::command]
async fn adjust_image(
    state: State<'_, AppState>,
    request: AdjustRequest,
) -> Result<AdjustResponse, String> {
    let started = Instant::now();
    let source = image::load_from_memory(&request.bytes).map_err(|e| e.to_string())?;

    // A preview runs on a smaller copy so the sliders stay live. The settings
    // are all per-pixel and scale-free, so what is shown is what will be
    // saved — levels and colour are read from the picture's own histogram,
    // which a fair downscale preserves.
    let working = if request.preview
        && request.max_px > 0
        && source.width().max(source.height()) > request.max_px
    {
        source.resize(request.max_px, request.max_px, image::imageops::FilterType::Triangle)
    } else {
        source
    };

    let (image, report) = mt_core::engine::image::adjust_image(&working, &request.options);

    let kind = if FileKind::sniff(&request.bytes) == FileKind::Png {
        FileKind::Png
    } else {
        FileKind::Jpeg
    };
    let encoded = mt_core::engine::image::encode::encode(&image, kind, 92, true)
        .map_err(|e| e.to_string())?;

    let output_path = if request.preview {
        None
    } else {
        let path = write_output(&state, &request.name, kind.extension(), &encoded)?;
        let _ = remember(
            &state,
            Recorded {
                tool: "adjust",
                recipe: serde_json::json!({ "tool": "adjust", "options": request.options }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: vec![(path.clone(), encoded.as_slice())],
                summary: format!(
                    "adjusted, {}×{}, {}",
                    report.width,
                    report.height,
                    format_size(encoded.len() as u64)
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
        Some(path.display().to_string())
    };

    Ok(AdjustResponse {
        output_path,
        image: data_url(kind, &encoded),
        width: report.width,
        height: report.height,
        size: encoded.len() as u64,
        warnings: report.warnings,
    })
}

/// The machine's own sRGB profile, for the archival output intent.
///
/// Built here rather than found.
///
/// The Windows shell reads the one every Windows install already has, at a
/// fixed path under System32. Android has no such file: there is no directory
/// of ICC profiles on a phone, and the colour management it does have is not
/// exposed as profile bytes. So a PDF/A came out of here with no output
/// intent, which is not a crash - the engine reports `profileFound: false`
/// and the screen says so - but it is a less conformant file than the same
/// job produces on a desktop, for a reason the person cannot act on.
///
/// Shipping a profile file would mean shipping somebody's copyrighted binary
/// and reasoning about its licence. Building one means neither: sRGB's
/// primaries and transfer curve are published in IEC 61966-2-1, and the bytes
/// below are those numbers in the layout ICC.1:2001-04 specifies. Nothing
/// here is copied from a profile; the structure is the standard's and the
/// values are the standard's.
///
/// Version 2 rather than 4 on purpose. PDF/A-1b wants a profile an ICC v2
/// reader can use, and this app offers A-1b as well as A-2b, so one v2
/// profile serves both where a v4 one would only serve the later part.
fn system_srgb_profile() -> Option<Vec<u8>> {
    Some(srgb_v2_profile())
}

/// s15Fixed16Number: the fixed-point format ICC uses for XYZ and gammas.
fn s15(value: f64) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}

/// An ICC v2 matrix/TRC display profile describing sRGB.
fn srgb_v2_profile() -> Vec<u8> {
    fn xyz_tag(x: f64, y: f64, z: f64) -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        t.extend_from_slice(&s15(x));
        t.extend_from_slice(&s15(y));
        t.extend_from_slice(&s15(z));
        t
    }

    // The sRGB transfer curve, sampled. A `curv` table rather than a single
    // gamma because sRGB's curve is not a pure power function: it is linear
    // near black and a 2.4 power with an offset above that, and calling it
    // "gamma 2.2" is the approximation this exists to avoid.
    fn trc_tag() -> Vec<u8> {
        const POINTS: usize = 1024;
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&(POINTS as u32).to_be_bytes());
        for i in 0..POINTS {
            let e = i as f64 / (POINTS - 1) as f64;
            let linear = if e <= 0.040_448_236_277_108_3 {
                e / 12.92
            } else {
                ((e + 0.055) / 1.055).powf(2.4)
            };
            let v = (linear * 65535.0).round().clamp(0.0, 65535.0) as u16;
            t.extend_from_slice(&v.to_be_bytes());
        }
        t
    }

    // textDescriptionType, which is what v2 uses for `desc`.
    fn desc_tag(text: &str) -> Vec<u8> {
        let ascii = format!("{text}\0");
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(ascii.len() as u32).to_be_bytes());
        t.extend_from_slice(ascii.as_bytes());
        t.extend_from_slice(&[0u8; 4]); // unicode language code
        t.extend_from_slice(&[0u8; 4]); // unicode count
        t.extend_from_slice(&[0u8; 2]); // scriptcode code
        t.push(0); // scriptcode count
        t.extend_from_slice(&[0u8; 67]); // scriptcode, fixed width
        t
    }

    fn text_tag(text: &str) -> Vec<u8> {
        let mut t = b"text\0\0\0\0".to_vec();
        t.extend_from_slice(text.as_bytes());
        t.push(0);
        t
    }

    let trc = trc_tag();
    // The three channels share one curve, as real sRGB profiles do: the tag
    // table may point three signatures at one run of bytes.
    let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", desc_tag("sRGB IEC61966-2.1")),
        (b"wtpt", xyz_tag(0.964_20, 1.0, 0.824_91)),
        (b"rXYZ", xyz_tag(0.436_07, 0.222_49, 0.013_92)),
        (b"gXYZ", xyz_tag(0.385_15, 0.716_87, 0.097_08)),
        (b"bXYZ", xyz_tag(0.143_07, 0.060_61, 0.714_10)),
        (b"rTRC", trc.clone()),
        (b"gTRC", trc.clone()),
        (b"bTRC", trc),
        (b"cprt", text_tag("Built from IEC 61966-2-1; no profile was copied.")),
    ];

    // Lay the tag data out first, so the table can point at it. Identical
    // runs are stored once and pointed at three times, which is what keeps
    // the three transfer curves from tripling the size.
    let table_len = 4 + tags.len() * 12;
    let mut body: Vec<u8> = Vec::new();
    let mut entries: Vec<(&[u8; 4], u32, u32)> = Vec::new();
    for (sig, data) in &tags {
        let at = body
            .windows(data.len())
            .position(|w| w == data.as_slice())
            .filter(|start| start % 4 == 0);
        let offset = match at {
            Some(found) => found,
            None => {
                let start = body.len();
                body.extend_from_slice(data);
                while body.len() % 4 != 0 {
                    body.push(0);
                }
                start
            }
        };
        entries.push((sig, (128 + table_len + offset) as u32, data.len() as u32));
    }

    let total = 128 + table_len + body.len();
    let mut out = Vec::with_capacity(total);

    // --- header, 128 bytes ---
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&[0u8; 4]); // preferred CMM: none
    out.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]); // version 2.1
    out.extend_from_slice(b"mntr"); // display device
    out.extend_from_slice(b"RGB "); // data colour space
    out.extend_from_slice(b"XYZ "); // profile connection space
    out.extend_from_slice(&[0u8; 12]); // created: left empty, so builds match
    out.extend_from_slice(b"acsp"); // the signature that says this is one
    out.extend_from_slice(&[0u8; 4]); // platform
    out.extend_from_slice(&[0u8; 4]); // flags
    out.extend_from_slice(&[0u8; 4]); // device manufacturer
    out.extend_from_slice(&[0u8; 4]); // device model
    out.extend_from_slice(&[0u8; 8]); // device attributes
    out.extend_from_slice(&[0u8; 4]); // rendering intent: perceptual
    out.extend_from_slice(&s15(0.964_20)); // PCS illuminant, which ICC fixes
    out.extend_from_slice(&s15(1.0)); // at D50 and nowhere else
    out.extend_from_slice(&s15(0.824_91));
    out.extend_from_slice(&[0u8; 4]); // creator
    out.extend_from_slice(&[0u8; 16]); // profile id: not computed
    out.extend_from_slice(&[0u8; 28]); // reserved

    // --- tag table ---
    out.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for (sig, offset, size) in &entries {
        out.extend_from_slice(*sig);
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&size.to_be_bytes());
    }

    out.extend_from_slice(&body);
    out
}

#[tauri::command]
async fn pdf_to_archive(
    state: State<'_, AppState>,
    request: ArchiveRequest,
) -> Result<ArchiveResponse, String> {
    let started = Instant::now();

    if request.check_only {
        let report = mt_core::engine::pdf::check_archive(&request.bytes, request.part)
            .map_err(|e| e.to_string())?;
        return Ok(ArchiveResponse {
            output_path: None,
            conformant: report.conformant,
            part: report.part,
            applied: report.applied,
            blockers: report.blockers,
            note: report.note,
            size: 0,
            profile_found: system_srgb_profile().is_some(),
        });
    }

    let icc = system_srgb_profile();
    let profile_found = icc.is_some();
    let options = mt_core::engine::pdf::ArchiveOptions {
        part: request.part,
        icc,
        title: request.title.clone(),
        author: request.author.clone(),
    };

    let (bytes, report) =
        mt_core::engine::pdf::to_archive(&request.bytes, &options).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &bytes)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "pdf-archive",
            recipe: serde_json::json!({
                "tool": "pdf-archive",
                "part": report.part,
                "conformant": report.conformant,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), bytes.as_slice())],
            summary: format!(
                "{}, {}",
                report.part,
                if report.conformant { "checks passed" } else { "not conformant" }
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(ArchiveResponse {
        output_path: Some(path.display().to_string()),
        conformant: report.conformant,
        part: report.part,
        applied: report.applied,
        blockers: report.blockers,
        note: report.note,
        size: bytes.len() as u64,
        profile_found,
    })
}

/// Space Grotesk Bold, 32 KB, carried in the binary.
///
/// The app already sets its own headings in this face — it is what the
/// `.display` class draws with — so the captions are now in the same type as
/// the rest of Kitbox rather than in whatever the phone happened to have.
///
/// SIL Open Font License 1.1. The licence travels beside the file in
/// `fonts/LICENSE-SpaceGrotesk.txt`, which is what the OFL asks for, and
/// `the_bundled_face_keeps_its_licence` fails if that file goes missing.
const BUNDLED_DISPLAY_FONT: &[u8] = include_bytes!("../fonts/SpaceGrotesk-Bold.ttf");

/// A heavy face for captions. Always this one.
///
/// Impact is what this look is made of, and no Android device has it. Nor is
/// there any true heavy sans to fall back on: asking for `Roboto-Black.ttf`,
/// `RobotoCondensed-Bold.ttf` or `Roboto-Bold.ttf` gets nothing on a current
/// phone, because bold is an axis inside `Roboto-Regular.ttf` now rather than
/// a file of its own, and `DroidSans-Bold.ttf` is an 18-byte symlink onto
/// that same regular face. Measured on API 36: all three heavy names missing,
/// and the lookup landing on `RobotoStatic-Regular.ttf` — captions rendered
/// in a regular weight, legible but thin.
///
/// So the face is carried rather than looked for. It costs 32 KB and buys
/// the same captions on every phone, which for a tool whose whole output is
/// the lettering is worth more than matching the host.
fn caption_font() -> Result<Vec<u8>, String> {
    Ok(BUNDLED_DISPLAY_FONT.to_vec())
}

#[tauri::command]
async fn make_meme(
    state: State<'_, AppState>,
    request: MemeRequest,
) -> Result<MemeResponse, String> {
    let started = Instant::now();
    let font = caption_font()?;
    let (image, report) = mt_core::engine::image::meme(&request.bytes, &font, &request.options)
        .map_err(|e| e.to_string())?;

    // PNG: a caption has hard edges against flat colour, which is exactly what
    // JPEG smears.
    let encoded = mt_core::engine::image::encode::encode(&image, FileKind::Png, 100, true)
        .map_err(|e| e.to_string())?;

    let output_path = if request.preview {
        None
    } else {
        let path = write_output(&state, &request.name, "png", &encoded)?;
        let _ = remember(
            &state,
            Recorded {
                tool: "meme",
                recipe: serde_json::json!({ "tool": "meme", "options": request.options }),
                inputs: vec![(request.name.clone(), request.bytes.as_slice())],
                outputs: vec![(path.clone(), encoded.as_slice())],
                summary: format!(
                    "captioned, {}×{}, {}",
                    report.width,
                    report.height,
                    format_size(encoded.len() as u64)
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
        Some(path.display().to_string())
    };

    Ok(MemeResponse {
        output_path,
        image: data_url(FileKind::Png, &encoded),
        width: report.width,
        height: report.height,
        top_lines: report.top_lines,
        bottom_lines: report.bottom_lines,
        size: encoded.len() as u64,
        warnings: report.warnings,
    })
}

/// A batch in flight.
///
/// The screen sends one file per call rather than the whole pile, and this is
/// what remembers the run between those calls. Measured, not assumed: a 4 MB
/// photo crosses the IPC boundary as about 14 MB of JSON, so forty of them in
/// a single message would be half a gigabyte in one string — the size of job
/// this screen exists for would be the one that broke it. A file at a time
/// keeps the peak at one file, and makes Stop land at the next file instead
/// of at the end.
struct BatchSession {
    op: mt_core::batch::BatchOp,
    /// Every file's name, in the order they will be sent. Knowing them up
    /// front is what lets a stopped run account for the files it never
    /// reached without the screen having to ship their bytes across to be
    /// told so.
    names: Vec<String>,
    started: Instant,
    cancel: mt_core::job::Cancel,
    outcomes: Vec<mt_core::batch::ItemOutcome>,
    paths: Vec<String>,
    /// Kept for the history entry written at the end. These are outputs, the
    /// small end of every operation here, so holding them costs little.
    outputs: Vec<(PathBuf, Vec<u8>)>,
}

static BATCH: std::sync::Mutex<Option<BatchSession>> = std::sync::Mutex::new(None);

/// Begin a run. Any previous one is abandoned.
///
/// Replacing rather than refusing is deliberate: a window that closed mid-run
/// would otherwise leave a session nobody can clear, and the app would refuse
/// to batch again until it restarted.
#[tauri::command]
async fn batch_start(op: mt_core::batch::BatchOp, names: Vec<String>) -> Result<(), String> {
    let mut guard = BATCH.lock().map_err(|_| "could not start the batch")?;
    if let Some(previous) = guard.as_ref() {
        previous.cancel.cancel();
    }
    *guard = Some(BatchSession {
        op,
        names,
        started: Instant::now(),
        cancel: mt_core::job::Cancel::new(),
        outcomes: Vec::new(),
        paths: Vec::new(),
        outputs: Vec::new(),
    });
    Ok(())
}

/// Do one file, and say what happened to it.
#[tauri::command]
async fn batch_item(
    state: State<'_, AppState>,
    name: String,
    bytes: Wire,
) -> Result<BatchStep, String> {
    // The op and the flag are copied out so the lock isn't held while the file
    // is worked on — otherwise Stop would queue behind the very file it is
    // trying to interrupt.
    let (op, cancel) = {
        let guard = BATCH.lock().map_err(|_| "the batch is busy")?;
        let session = guard.as_ref().ok_or("no batch is running")?;
        (session.op.clone(), session.cancel.clone())
    };

    let (outcome, written) = if cancel.is_cancelled() {
        (mt_core::batch::ItemOutcome::Skipped { name }, None)
    } else {
        let item = mt_core::batch::Item { name, bytes: bytes.into_vec() };
        let mut result =
            mt_core::batch::run(std::slice::from_ref(&item), &op, &mt_core::job::Silent, &cancel);
        let outcome = result.outcomes.pop().ok_or("the file produced no answer")?;
        match result.files.pop() {
            Some((out_name, out_bytes)) => {
                let extension =
                    out_name.rsplit_once('.').map(|(_, e)| e).unwrap_or("bin").to_string();
                let path = write_output(&state, &out_name, &extension, &out_bytes)
                    .map_err(|e| format!("could not write {out_name}: {e}"))?;
                (outcome, Some((path, out_bytes)))
            }
            None => (outcome, None),
        }
    };

    let mut guard = BATCH.lock().map_err(|_| "the batch is busy")?;
    let session = guard.as_mut().ok_or("no batch is running")?;
    session.outcomes.push(outcome.clone());
    let shown = written.map(|(path, bytes)| {
        let shown = path.display().to_string();
        session.paths.push(shown.clone());
        session.outputs.push((path, bytes));
        shown
    });
    Ok(BatchStep { outcome, path: shown, done: session.outcomes.len() })
}

/// End the run: one history entry, and the totals for the screen.
#[tauri::command]
async fn batch_finish(state: State<'_, AppState>) -> Result<BatchResponse, String> {
    let mut session = {
        let mut guard = BATCH.lock().map_err(|_| "the batch is busy")?;
        guard.take().ok_or("no batch is running")?
    };

    // Whatever the screen stopped sending — because you pressed Stop, or
    // because something broke — is still part of the run, and says so by name.
    for name in session.names.iter().skip(session.outcomes.len()) {
        session.outcomes.push(mt_core::batch::ItemOutcome::Skipped { name: name.clone() });
    }
    let total = session.names.len();

    let done = session.outcomes.iter().filter(|o| o.is_done()).count() as u32;
    let failed = session.outcomes.iter().filter(|o| o.is_failure()).count() as u32;
    let short = session.outcomes.iter().filter(|o| o.fell_short()).count() as u32;

    // One history entry for the run, not one per file: forty rows for a single
    // action would bury everything else in the gallery.
    if !session.outputs.is_empty() {
        let recorded = remember_run(
            &state,
            Recorded {
                tool: "batch",
                recipe: serde_json::json!({
                    "tool": "batch",
                    "op": session.op,
                    "files": total,
                }),
                inputs: Vec::new(),
                outputs: session
                    .outputs
                    .iter()
                    .map(|(path, bytes)| (path.clone(), bytes.as_slice()))
                    .collect(),
                summary: format!(
                    "{} on {} file{} — {done} done, {failed} failed",
                    session.op.describe(),
                    total,
                    if total == 1 { "" } else { "s" }
                ),
                duration_ms: session.started.elapsed().as_millis() as i64,
            },
        );
        // The run itself succeeded; say so on the console rather than failing
        // it, but don't swallow the reason — a gallery quietly not recording
        // is the kind of fault nobody notices for weeks.
        if let Err(e) = recorded {
            eprintln!("batch: the run finished but history did not record it: {e}");
        }
    }

    Ok(BatchResponse {
        done,
        failed,
        short,
        cancelled: session.cancel.is_cancelled(),
        outcomes: session.outcomes,
        paths: session.paths,
        folder: state.output_dir.display().to_string(),
    })
}

/// Stop the batch that is running, if there is one.
///
/// The file already in flight finishes — interrupting an encode would leave a
/// half-written file — and everything after it is reported as not reached.
#[tauri::command]
async fn cancel_batch() -> Result<bool, String> {
    let guard = BATCH.lock().map_err(|_| "could not reach the running batch")?;
    match guard.as_ref() {
        Some(session) => {
            session.cancel.cancel();
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Every preset the app knows about, and anything in the folder it couldn't
/// read.
#[tauri::command]
async fn list_presets(state: State<'_, AppState>) -> Result<presets::Loaded, String> {
    Ok(presets::load(&state.preset_dir))
}

/// Add or change one preset. Bundled ones are never touched; this writes your
/// version, which takes precedence by id.
#[tauri::command]
async fn save_preset(
    state: State<'_, AppState>,
    preset: mt_core::preset::Preset,
) -> Result<presets::Loaded, String> {
    presets::save(&state.preset_dir, preset)?;
    Ok(presets::load(&state.preset_dir))
}

/// Drop your version of a preset. If it replaced a bundled one, that comes
/// back; if it was your own, it is gone.
#[tauri::command]
async fn delete_preset(state: State<'_, AppState>, id: String) -> Result<presets::Loaded, String> {
    presets::forget(&state.preset_dir, &id)?;
    Ok(presets::load(&state.preset_dir))
}

/// Measure a file against a preset, and say what was compared.
#[tauri::command]
async fn check_preset(request: CheckRequest) -> Result<mt_core::preset::Report, String> {
    Ok(mt_core::preset::check(&request.bytes, &request.preset))
}

/// Make a file that conforms, then check it and report honestly.
#[tauri::command]
async fn fix_preset(
    state: State<'_, AppState>,
    request: FixRequest,
) -> Result<FixResponse, String> {
    let started = Instant::now();
    let fixed = mt_core::preset::fix(&request.bytes, &request.preset, Bias::Balanced)
        .map_err(|e| e.to_string())?;

    let path = write_output(&state, &request.name, &fixed.extension, &fixed.bytes)?;
    let _ = remember(
        &state,
        Recorded {
            tool: "preset-fix",
            recipe: serde_json::json!({ "tool": "preset-fix", "preset": request.preset }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), fixed.bytes.as_slice())],
            summary: format!(
                "{} — {}{}",
                request.preset.name,
                format_size(fixed.bytes.len() as u64),
                if fixed.report.fits { "" } else { ", still short" }
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(FixResponse {
        size: fixed.bytes.len() as u64,
        report: fixed.report,
        steps: fixed.steps,
        shortfall: fixed.shortfall,
        output_path: path.display().to_string(),
        preview: {
            // A picture can be shown straight back; a PDF cannot, and saying
            // nothing is better than a broken frame.
            let kind = FileKind::sniff(&fixed.bytes);
            kind.is_image().then(|| data_url(kind, &fixed.bytes))
        },
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RerunRequest {
    /// The history entry whose recipe to repeat.
    hash: String,
    name: String,
    bytes: Wire,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RerunResponse {
    summary: String,
    /// Where each file went, in the order they were made.
    paths: Vec<String>,
}

/// Do a past job again, on a file you choose now.
///
/// The recipe is read from history rather than passed in: what gets replayed
/// is what was recorded at the time, not something the screen reconstructed.
#[tauri::command]
async fn rerun_recipe(
    state: State<'_, AppState>,
    request: RerunRequest,
) -> Result<RerunResponse, String> {
    let started = Instant::now();

    let recorded = {
        let store = state.store.lock().map_err(|_| "history is busy")?;
        store
            .lineage(&request.hash)
            .map_err(|e| e.to_string())?
            .into_iter()
            .next()
            .ok_or("that entry has no recorded settings to repeat")?
    };

    let status = recipe::inspect(&recorded.recipe);
    if !status.can {
        return Err(status.why.unwrap_or_else(|| "this one can't be repeated".into()));
    }
    let parsed: recipe::Recipe =
        serde_json::from_str(&recorded.recipe).map_err(|e| e.to_string())?;

    let produced = recipe::run(&parsed, &request.name, &request.bytes)?;

    let mut paths = Vec::new();
    for (name, bytes) in &produced.files {
        let extension = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("bin");
        paths.push(write_output(&state, name, extension, bytes)?.display().to_string());
    }

    // Recorded under the tool that originally ran, with the same recipe, so a
    // replay can itself be replayed and the gallery reads the same either way.
    let _ = remember(
        &state,
        Recorded {
            tool: &recorded.tool,
            recipe: serde_json::from_str(&recorded.recipe).unwrap_or(serde_json::Value::Null),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: produced
                .files
                .iter()
                .zip(paths.iter())
                .map(|((_, bytes), path)| (PathBuf::from(path), bytes.as_slice()))
                .collect(),
            summary: format!("{} (run again)", produced.summary),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(RerunResponse { summary: produced.summary, paths })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Swept {
    /// Entries whose file had gone, now forgotten.
    forgotten: u32,
    /// Stored copies nothing pointed at any more.
    loose: u32,
    /// Bytes the store got back.
    freed: u64,
}

/// Forget one entry: its row, its job, and Kitbox's copy of the bytes.
///
/// The finished file in your output folder is yours and is left alone — this
/// is the gallery's copy, which is the only one Kitbox put anywhere you didn't
/// ask for.
#[tauri::command]
async fn forget_entry(state: State<'_, AppState>, hash: String) -> Result<UsageResponse, String> {
    {
        let store = state.store.lock().map_err(|_| "history is busy")?;
        store.forget(&hash).map_err(|e| e.to_string())?;
    }
    storage_usage(state)
}

/// Forget every entry whose file is no longer where it was written.
///
/// What this is for: files get moved, renamed and deleted outside the app, and
/// an entry pointing at nothing is worse than no entry — it offers to show you
/// a file that isn't there. Pinned entries are left alone, because pinning is
/// how you say you want the stored copy kept whatever happens to the original.
#[tauri::command]
async fn tidy_history(state: State<'_, AppState>) -> Result<Swept, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;

    let mut forgotten = 0;
    let mut loose = 0;
    let mut freed = 0;

    for file in store.all_files().map_err(|e| e.to_string())? {
        if file.pinned {
            continue;
        }
        // No recorded path means it was an input Kitbox was handed, not a file
        // it wrote. There is nothing on disk to have gone missing.
        let Some(path) = file.source_path.as_deref() else {
            continue;
        };
        if Path::new(path).exists() {
            continue;
        }
        store.forget(&file.hash).map_err(|e| e.to_string())?;
        forgotten += 1;
        freed += file.size;
    }

    // Then the copies left holding space nothing can reach — which is mostly
    // what forgetting the entries above just created.
    for file in store.unreachable().map_err(|e| e.to_string())? {
        if file.pinned {
            continue;
        }
        store.forget(&file.hash).map_err(|e| e.to_string())?;
        loose += 1;
        freed += file.size;
    }

    Ok(Swept { forgotten, loose, freed })
}

/// How much a tidy-up would remove, so the panel can offer it rather than do
/// it and report afterwards.
#[tauri::command]
async fn count_missing(state: State<'_, AppState>) -> Result<u32, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;

    let gone = store
        .all_files()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|f| !f.pinned && f.source_path.as_deref().is_some_and(|p| !Path::new(p).exists()))
        .count();
    let loose =
        store.unreachable().map_err(|e| e.to_string())?.iter().filter(|f| !f.pinned).count();

    Ok((gone + loose) as u32)
}

/// What a right-click produced, for the screen to show.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellRun {
    /// "compress" or "open".
    kind: String,
    /// One line for the heading: "Compressed 3 files to 50 KB–100 KB".
    summary: String,
    outcomes: Vec<mt_core::batch::ItemOutcome>,
    paths: Vec<String>,
    /// For "open": the files themselves, to put on a screen.
    files: Vec<LoadedFile>,
    folder: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedFile {
    name: String,
    bytes: Wire,
}

/// The last result, kept for a frontend that wasn't listening yet.
///
/// A launch from Explorer starts the app and emits before the screen has
/// mounted, so the event alone would be lost exactly when the app was opened
/// by the menu — which is most of the time.
static LAST_RUN: Mutex<Option<ShellRun>> = Mutex::new(None);

/// Take whatever another app shared, for the screen to open.
///
/// Two sources, in order. `LAST_RUN` is the Windows shell's slot, kept
/// because the shape is right and the batch path still fills it. The staging
/// manifest is Android's: `Incoming.kt` writes it when a share starts the
/// activity, which is usually before this page exists to be told.
#[tauri::command]
async fn take_shell_run(state: State<'_, AppState>) -> Result<Option<ShellRun>, String> {
    if let Some(run) = LAST_RUN.lock().map_err(|_| "busy")?.take() {
        return Ok(Some(run));
    }
    take_incoming(&state.incoming)
}

/// Start handing a file over in pieces, and get back a name for it.
///
/// The page sends a file as base64 in one message, which is the cheapest
/// thing that works and is fine for most of them: a form photograph is two
/// megabytes. It stops being fine at the top of the range, where a webview
/// holding the whole file, the whole base64 of it and the message besides is
/// three copies of something already large, on a device that kills an app
/// for asking.
///
/// So above a threshold the page slices the file instead and sends it a few
/// megabytes at a time, and passes the token where the bytes would have
/// gone. Nothing else changes: [`Wire`] resolves it, so every command that
/// takes bytes already accepts one.
#[tauri::command]
async fn stage_begin() -> Result<String, String> {
    let dir = STAGE_DIR.get().ok_or("there is nowhere to stage files")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;

    // Unique without a dependency: the clock, and a counter for the case of
    // two calls inside one tick.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let token = format!("{now:x}-{count:x}");

    std::fs::write(staged_path(&token)?, []).map_err(|e| format!("could not begin: {e}"))?;
    Ok(token)
}

/// Append a piece, and say how much has arrived.
///
/// The piece is plain base64 rather than a [`Wire`], deliberately: a `Wire`
/// is vetted as a whole file, and the first slice of a photograph carries a
/// header that reads as one - a complete set of dimensions and no pixels -
/// which would have the ceiling refuse the very uploads this exists to make
/// possible.
#[tauri::command]
async fn stage_chunk(token: String, chunk: String) -> Result<u64, String> {
    use std::io::Write as _;

    let path = staged_path(&token)?;
    let piece = base64::engine::general_purpose::STANDARD
        .decode(chunk.as_bytes())
        .map_err(|e| format!("that piece was not base64: {e}"))?;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(|_| "that handover has already finished or been abandoned".to_string())?;
    file.write_all(&piece).map_err(|e| format!("could not write a piece: {e}"))?;

    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    if total as usize > MOST_BYTES {
        // Stopped here rather than at the end: the point of arriving in
        // pieces is never to hold the whole thing, and a file that cannot be
        // worked on should not be finished being copied first.
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!(
            "that file is larger than {}, which is more than this phone can work on in one piece",
            format_size(MOST_BYTES as u64)
        ));
    }
    Ok(total)
}

/// Throw away a handover that will not be finished.
#[tauri::command]
async fn stage_abort(token: String) -> Result<(), String> {
    let _ = std::fs::remove_file(staged_path(&token)?);
    Ok(())
}

/// Which tool a launcher shortcut or the Quick Settings tile asked for.
///
/// Taken rather than read, like a share: a shortcut opens one screen once,
/// and coming back to the app later should not open it again.
///
/// The name is not checked here. `MainActivity` is exported, so any app can
/// start it with any action, and the Kotlin side already refuses to write
/// anything outside its own short list; the screen then checks what it gets
/// against its own tiles before opening one. Two cheap checks at the ends
/// beat a third list in the middle that can drift from both.
#[tauri::command]
async fn take_opening(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let Ok(text) = std::fs::read_to_string(&state.opening) else {
        // Nothing was asked for, which is the ordinary case on every start.
        return Ok(None);
    };
    let _ = std::fs::remove_file(&state.opening);

    let tool = text.trim();
    Ok(if tool.is_empty() { None } else { Some(tool.to_string()) })
}

/// One staged file, as `Incoming.kt` wrote it down.
#[derive(Debug, Deserialize)]
struct Staged {
    name: String,
    path: String,
}

/// Read the staging manifest and clear it.
///
/// Taking rather than reading: the files are handed over once, and a share
/// that has been opened should not reappear the next time the app is resumed.
/// The manifest goes first, so a batch that cannot be read is still not
/// offered a second time.
fn take_incoming(manifest: &Path) -> Result<Option<ShellRun>, String> {
    let text = match std::fs::read_to_string(manifest) {
        Ok(text) => text,
        // Nothing was shared, which is the ordinary case on every start.
        Err(_) => return Ok(None),
    };
    let _ = std::fs::remove_file(manifest);

    let staged: Vec<Staged> = serde_json::from_str(&text)
        .map_err(|e| format!("the shared files could not be read: {e}"))?;

    let mut files = Vec::new();
    for item in staged {
        match std::fs::read(&item.path) {
            Ok(bytes) => files.push(LoadedFile { name: item.name, bytes: Wire(bytes) }),
            // One file that has gone should not lose the rest of a batch.
            Err(e) => eprintln!("incoming: {} could not be read: {e}", item.name),
        }
        let _ = std::fs::remove_file(&item.path);
    }

    if files.is_empty() {
        return Ok(None);
    }

    Ok(Some(ShellRun {
        kind: "open".into(),
        summary: format!(
            "{} shared {}",
            files.len(),
            if files.len() == 1 { "file" } else { "files" }
        ),
        outcomes: Vec::new(),
        paths: Vec::new(),
        files,
        folder: String::new(),
    }))
}

/// Hand a finished file to another app.
///
/// What "Show in folder" became. The folder it would open is private to this
/// app and no file manager will show it, so the button offers the file to
/// wherever it is actually going instead.
#[tauri::command]
async fn share_output(path: String) -> Result<(), String> {
    share_file(&path)
}

/// Find one of our own Kotlin classes from a thread Rust attached.
///
/// Such a thread gets the *system* class loader, which knows nothing that
/// came out of the APK, so `FindClass` on a class of ours simply fails there.
/// The application's own loader knows them all, and the application context
/// is where to ask for it.
#[cfg(target_os = "android")]
fn kotlin_class<'a>(
    env: &mut jni::JNIEnv<'a>,
    context: &jni::objects::JObject<'a>,
    name: &str,
) -> Result<jni::objects::JClass<'a>, String> {
    use jni::objects::{JClass, JValue};

    let found = (|| -> Result<JClass<'a>, jni::errors::Error> {
        let loader =
            env.call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
        let wanted = env.new_string(name)?;
        let class = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&wanted)],
            )?
            .l()?;
        Ok(JClass::from(class))
    })();
    found.map_err(|e| format!("{name} could not be found: {e}"))
}

/// Whether a call left an exception pending, clearing it if so.
///
/// It has to be cleared, or the next JNI call on this thread fails carrying
/// this one - which reads in the log as the wrong thing having gone wrong.
#[cfg(target_os = "android")]
fn threw(env: &mut jni::JNIEnv<'_>) -> bool {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
        return true;
    }
    false
}

/// Call `Sharing.shareFile` with the application context.
///
/// Everything that needs to know how Android thinks - providers, grants,
/// chooser flags - is in `Sharing.kt`, so this end is one static call and the
/// error handling around it.
#[cfg(target_os = "android")]
fn share_file(path: &str) -> Result<(), String> {
    use jni::objects::{JObject, JValue};

    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("no Java VM: {e}"))?;
    let mut env = vm.attach_current_thread().map_err(|e| format!("no JNI thread: {e}"))?;

    // The application context, not the activity: that is what tao leaves
    // behind on the way up, and it is enough, because the chooser is started
    // in a task of its own anyway.
    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let class = kotlin_class(&mut env, &context, "com.kitbox.android.Sharing")?;

    let jpath = env.new_string(path).map_err(|e| e.to_string())?;
    let called = env.call_static_method(
        &class,
        "shareFile",
        "(Landroid/content/Context;Ljava/lang/String;)V",
        &[JValue::Object(&context), JValue::Object(&jpath)],
    );

    if threw(&mut env) {
        return Err("the share sheet could not be opened".into());
    }
    called.map(|_| ()).map_err(|e| e.to_string())
}

/// Call `Publishing.publish`, and say what name MediaStore settled on.
///
/// `None` rather than an error when the file was not published: the Kotlin
/// side has already said why in the log, and there is nothing the caller can
/// do about it except carry on, which it would anyway.
#[cfg(target_os = "android")]
fn publish_file(path: &Path) -> Result<Option<String>, String> {
    use jni::objects::{JObject, JString, JValue};

    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("no Java VM: {e}"))?;
    let mut env = vm.attach_current_thread().map_err(|e| format!("no JNI thread: {e}"))?;

    let context = unsafe { JObject::from_raw(ctx.context().cast()) };
    let class = kotlin_class(&mut env, &context, "com.kitbox.android.Publishing")?;

    let jpath = env.new_string(path.to_string_lossy().as_ref()).map_err(|e| e.to_string())?;
    let called = env.call_static_method(
        &class,
        "publish",
        "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
        &[JValue::Object(&context), JValue::Object(&jpath)],
    );

    if threw(&mut env) {
        return Err("MediaStore refused the file".into());
    }

    let settled = called.and_then(|v| v.l()).map_err(|e| e.to_string())?;
    if settled.is_null() {
        return Ok(None);
    }
    let name: String = env.get_string(&JString::from(settled)).map_err(|e| e.to_string())?.into();
    Ok(Some(name))
}

/// Neither exists off Android, and the host build is only here for the engine
/// tests. Said rather than silently doing nothing.
#[cfg(not(target_os = "android"))]
fn share_file(_path: &str) -> Result<(), String> {
    Err("the share sheet is Android's".into())
}

#[cfg(not(target_os = "android"))]
fn publish_file(_path: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

/// Keep an entry whatever else is tidied away.
///
/// Pinning is the one thing that stops a sweep: it says this copy matters
/// beyond the file it came from. Forgetting a pinned entry on purpose still
/// works — that is an explicit answer to an explicit question.
#[tauri::command]
async fn set_pinned(
    state: State<'_, AppState>,
    hash: String,
    pinned: bool,
) -> Result<bool, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    store.set_pinned(&hash, pinned).map_err(|e| e.to_string())?;
    Ok(pinned)
}

/// One file in a chain, enough to draw it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    hash: String,
    name: String,
    kind: String,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumb_hash: Option<String>,
    pinned: bool,
    /// False when the row is gone — the chain still shows the step, because
    /// "this came from something that has since been forgotten" is worth
    /// knowing.
    known: bool,
}

/// One step in the story of a file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Telling {
    tool: String,
    summary: String,
    created_at: i64,
    duration_ms: i64,
    /// The settings, pretty-printed, for anyone who wants to read them.
    recipe: String,
    from: Option<Link>,
    to: Option<Link>,
}

/// Everything history knows about one file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Story {
    /// The file itself.
    file: Option<Link>,
    /// What produced it, oldest first.
    chain: Vec<Telling>,
    /// What has been made from it since.
    derivatives: Vec<Telling>,
}

/// The chain that produced a file, and anything made from it.
///
/// This is what the gallery was always for: a file is not a thing on its own,
/// it is the latest step of something — the scan, then the compressed copy,
/// then the signed one. Until now that chain was recorded and never shown.
#[tauri::command]
async fn entry_story(state: State<'_, AppState>, hash: String) -> Result<Story, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;

    let link = |hash: &str| -> Option<Link> {
        if hash.is_empty() {
            return None;
        }
        Some(match store.get(hash).ok().flatten() {
            Some(record) => Link {
                hash: record.hash,
                name: record.name,
                kind: record.kind,
                size: record.size,
                thumb_hash: record.thumb_hash,
                pinned: record.pinned,
                known: true,
            },
            // Forgotten, or never stored: the step still happened.
            None => Link {
                hash: hash.to_string(),
                name: "a file no longer kept".into(),
                kind: String::new(),
                size: 0,
                thumb_hash: None,
                pinned: false,
                known: false,
            },
        })
    };

    let tell = |job: mt_store::JobRecord| Telling {
        tool: job.tool,
        summary: job.summary,
        created_at: job.created_at,
        duration_ms: job.duration_ms,
        recipe: serde_json::from_str::<serde_json::Value>(&job.recipe)
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or(job.recipe),
        from: link(&job.input_hash),
        to: link(&job.output_hash),
    };

    let chain: Vec<Telling> =
        store.lineage(&hash).map_err(|e| e.to_string())?.into_iter().map(tell).collect();
    let derivatives: Vec<Telling> =
        store.derivatives(&hash).map_err(|e| e.to_string())?.into_iter().map(tell).collect();

    Ok(Story { file: link(&hash), chain, derivatives })
}

/// The rule history follows when nobody is watching.
#[tauri::command]
async fn retention(state: State<'_, AppState>) -> Result<retention::Policy, String> {
    Ok(retention::load(&state.preset_dir))
}

/// What the rule would take right now, whether or not it is on.
///
/// This is what makes turning it on a decision rather than a hope: the screen
/// can say "this would forget 12 things and free 40 MB" before anything is
/// forgotten.
#[tauri::command]
async fn retention_preview(
    state: State<'_, AppState>,
    policy: retention::Policy,
) -> Result<retention::Swept, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    retention::preview(&store, &policy, now_ms())
}

#[tauri::command]
async fn set_retention(
    state: State<'_, AppState>,
    policy: retention::Policy,
) -> Result<retention::Policy, String> {
    retention::save(&state.preset_dir, &policy)?;
    Ok(policy)
}

/// Apply the rule now, rather than waiting for the next start.
#[tauri::command]
async fn run_retention(
    state: State<'_, AppState>,
    policy: retention::Policy,
) -> Result<retention::Swept, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    // Running it by hand means running it: a policy that is saved but not yet
    // enabled still does what the preview just said it would.
    let asked = retention::Policy { enabled: true, ..policy };
    retention::run(&store, &asked, now_ms())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Where saved recipes live: one file, beside the presets, editable by hand.
fn chains_path(dir: &Path) -> PathBuf {
    dir.join("recipes.json")
}

fn load_chains(dir: &Path) -> Vec<mt_core::chain::Chain> {
    std::fs::read_to_string(chains_path(dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

#[tauri::command]
async fn recipes(state: State<'_, AppState>) -> Result<Vec<mt_core::chain::Chain>, String> {
    Ok(load_chains(&state.preset_dir))
}

/// Add or replace a recipe.
#[tauri::command]
async fn save_recipe(
    state: State<'_, AppState>,
    chain: mt_core::chain::Chain,
) -> Result<Vec<mt_core::chain::Chain>, String> {
    // Checked before it is written: a recipe that cannot work is better
    // refused here than at the moment someone drops forty files on it.
    chain.check().map_err(|e| e.to_string())?;

    let mut all = load_chains(&state.preset_dir);
    match all.iter().position(|c| c.id == chain.id) {
        Some(at) => all[at] = chain,
        None => all.push(chain),
    }
    write_chains(&state.preset_dir, &all)?;
    Ok(all)
}

#[tauri::command]
async fn delete_recipe(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<mt_core::chain::Chain>, String> {
    let mut all = load_chains(&state.preset_dir);
    all.retain(|c| c.id != id);
    write_chains(&state.preset_dir, &all)?;
    Ok(all)
}

fn write_chains(dir: &Path, chains: &[mt_core::chain::Chain]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(chains).map_err(|e| e.to_string())?;
    std::fs::write(chains_path(dir), json).map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRecipeRequest {
    chain: mt_core::chain::Chain,
    files: Vec<BatchFileDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchFileDto {
    name: String,
    bytes: Wire,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecipeRun {
    outcomes: Vec<mt_core::batch::ItemOutcome>,
    paths: Vec<String>,
    /// The steps the last file went through, as a readable list.
    steps: Vec<String>,
    done: u32,
    failed: u32,
}

/// Run a recipe over the files handed in.
///
/// One file per call would be tidier, but a recipe is usually run on a few
/// files at once and each one is small by the time it is saved — the pile that
/// needs the one-at-a-time treatment is Batch, which has it.
#[tauri::command]
async fn run_recipe(
    state: State<'_, AppState>,
    request: RunRecipeRequest,
) -> Result<RecipeRun, String> {
    let started = Instant::now();
    request.chain.check().map_err(|e| e.to_string())?;

    // Only read when a step needs one, and said plainly when there is none.
    let font = if request.chain.needs_font() { Some(system_font()?) } else { None };

    let mut outcomes = Vec::new();
    let mut paths = Vec::new();
    let mut written = Vec::new();
    let mut steps = Vec::new();

    for file in &request.files {
        match mt_core::chain::apply(&file.bytes, &request.chain, font.as_deref()) {
            Ok(applied) => {
                let name = rename_to(&file.name, &applied.extension);
                let path = write_output(&state, &name, &applied.extension, &applied.bytes)?;
                paths.push(path.display().to_string());
                written.push((path, applied.bytes.clone()));
                steps = applied.steps.clone();
                outcomes.push(mt_core::batch::ItemOutcome::Done(mt_core::batch::Produced {
                    name,
                    before: file.bytes.len() as u64,
                    after: applied.bytes.len() as u64,
                    extension: applied.extension,
                    note: applied
                        .short
                        .clone()
                        .unwrap_or_else(|| applied.steps.len().to_string() + " steps"),
                    short: applied.short.is_some(),
                }));
            }
            Err(e) => outcomes.push(mt_core::batch::ItemOutcome::Failed {
                name: file.name.clone(),
                why: e.to_string(),
            }),
        }
    }

    let done = outcomes.iter().filter(|o| o.is_done()).count() as u32;
    let failed = outcomes.iter().filter(|o| o.is_failure()).count() as u32;

    if !written.is_empty() {
        let _ = remember_run(
            &state,
            Recorded {
                tool: "recipe",
                recipe: serde_json::json!({ "tool": "recipe", "chain": request.chain }),
                inputs: Vec::new(),
                outputs: written
                    .iter()
                    .map(|(path, bytes)| (path.clone(), bytes.as_slice()))
                    .collect(),
                summary: format!(
                    "{} on {} file{} — {done} done, {failed} failed",
                    request.chain.name,
                    request.files.len(),
                    if request.files.len() == 1 { "" } else { "s" }
                ),
                duration_ms: started.elapsed().as_millis() as i64,
            },
        );
    }

    Ok(RecipeRun { outcomes, paths, steps, done, failed })
}

/// Give a file the extension the recipe ended with.
fn rename_to(name: &str, extension: &str) -> String {
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    format!("{stem}.{extension}")
}

#[tauri::command]
async fn pdf_to_markdown(
    state: State<'_, AppState>,
    request: MarkdownRequest,
) -> Result<MarkdownResponse, String> {
    let started = Instant::now();
    let (markdown, report) = mt_core::engine::pdf::to_markdown(&request.bytes, &request.options)
        .map_err(|e| e.to_string())?;

    // Writing an empty file would look like success; a scan gets the report
    // and nothing else.
    if report.pages_with_text == 0 {
        return Ok(MarkdownResponse { markdown, report, output_path: None });
    }

    let path = write_output(&state, &request.name, "md", markdown.as_bytes())?;
    let _ = remember(
        &state,
        Recorded {
            tool: "pdf-to-markdown",
            recipe: serde_json::json!({ "tool": "pdf-to-markdown", "options": request.options }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), markdown.as_bytes())],
            summary: format!(
                "{} of {} pages had text, {} characters",
                report.pages_with_text, report.pages, report.characters
            ),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(MarkdownResponse { markdown, report, output_path: Some(path.display().to_string()) })
}

/* ---------- repair ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepairRequest {
    bytes: Wire,
    name: String,
    /// Report what is wrong without writing anything.
    #[serde(default)]
    check: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RepairResponse {
    #[serde(flatten)]
    report: mt_core::engine::pdf::RepairReport,
    headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    original_size: u64,
}

#[tauri::command]
async fn repair_pdf(
    state: State<'_, AppState>,
    request: RepairRequest,
) -> Result<RepairResponse, String> {
    let started = Instant::now();
    let original_size = request.bytes.len() as u64;

    if request.check {
        let report = mt_core::engine::pdf::diagnose(&request.bytes);
        return Ok(RepairResponse {
            headline: report.headline(),
            report,
            output_path: None,
            size: None,
            original_size,
        });
    }

    let (output, report) =
        mt_core::engine::pdf::repair(&request.bytes).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "repair",
            recipe: serde_json::json!({ "tool": "repair" }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: report.headline(),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(RepairResponse {
        headline: report.headline(),
        report,
        output_path: Some(path.display().to_string()),
        size: Some(output.len() as u64),
        original_size,
    })
}

/* ---------- image watermark ---------- */

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum ImageMarkDto {
    Text(String),
    Logo(Vec<u8>),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageWatermarkRequest {
    bytes: Wire,
    name: String,
    mark: ImageMarkDto,
    options: mt_core::engine::image::ImageWatermarkOptions,
}

/// Read the first font this machine actually has, or the one we brought.
///
/// `mt-core` keeps the candidate list but never opens a file, so the reading
/// happens here, where knowing what kind of machine this is belongs.
///
/// The phone's own face is preferred: a watermark is meant to sit quietly on
/// someone's document, and the text a phone draws everything else in is the
/// one that looks least like it was pasted on. `RobotoStatic-Regular.ttf` is
/// the first candidate and is present on a stock build.
///
/// `BUNDLED_DISPLAY_FONT` is underneath it rather than instead of it, so a
/// ROM stripped of `/system/fonts` cannot turn "watermark this" into an
/// error. That was the plan's "bundled fallback in assets"; it had not been
/// built, and until now this function could genuinely fail.
fn system_font() -> Result<Vec<u8>, String> {
    for path in mt_core::engine::image::watermark::FONT_CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            return Ok(bytes);
        }
    }
    Ok(BUNDLED_DISPLAY_FONT.to_vec())
}

#[tauri::command]
async fn watermark_image(
    state: State<'_, AppState>,
    request: ImageWatermarkRequest,
) -> Result<TransformResponse, String> {
    let started = Instant::now();
    let mark = match &request.mark {
        ImageMarkDto::Text(text) => {
            mt_core::engine::image::ImageMark::Text { text: text.clone(), font: system_font()? }
        }
        ImageMarkDto::Logo(data) => mt_core::engine::image::ImageMark::Logo(data.clone()),
    };

    let output =
        mt_core::engine::image::watermark::watermark(&request.bytes, &mark, &request.options)
            .map_err(|e| e.to_string())?;

    let kind = FileKind::sniff(&output);
    let (width, height) =
        image::load_from_memory(&output).map(|i| (i.width(), i.height())).unwrap_or((0, 0));
    let path = write_output(&state, &request.name, kind.extension(), &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "watermark-image",
            recipe: serde_json::json!({
                "tool": "watermark-image",
                "options": request.options,
                // The logo's bytes would bloat every history row, so the recipe
                // records only that there was one.
                "mark": match &request.mark {
                    ImageMarkDto::Text(text) => serde_json::json!({ "text": text }),
                    ImageMarkDto::Logo(_) => serde_json::json!({ "logo": true }),
                },
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: format!("watermarked, {width}×{height}"),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(TransformResponse {
        output_path: path.display().to_string(),
        size: output.len() as u64,
        width,
        height,
        preview_url: data_url(kind, &output),
    })
}

/* ---------- crop ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CropRequest {
    bytes: Wire,
    name: String,
    #[serde(default)]
    pages: Option<String>,
    spec: mt_core::engine::pdf::CropSpec,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CropResponse {
    output_path: String,
    size: u64,
    #[serde(flatten)]
    report: mt_core::engine::pdf::CropReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[tauri::command]
async fn crop_pdf(
    state: State<'_, AppState>,
    request: CropRequest,
) -> Result<CropResponse, String> {
    let started = Instant::now();
    let total = mt_core::engine::pdf::page_count(&request.bytes).map_err(|e| e.to_string())?;

    let selection = match request.pages.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(spec) => Some(
            mt_core::engine::pdf::PageSelection::parse(spec, total).map_err(|e| e.to_string())?,
        ),
        None => None,
    };

    let (output, report) =
        mt_core::engine::pdf::crop(&request.bytes, selection.as_ref(), &request.spec)
            .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "crop-pdf",
            recipe: serde_json::json!({
                "tool": "crop-pdf",
                "pages": request.pages,
                "spec": request.spec,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: format!("cropped {} of {total} pages", report.pages_cropped),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(CropResponse {
        output_path: path.display().to_string(),
        size: output.len() as u64,
        note: report.note(),
        report,
    })
}

/* ---------- page numbers ---------- */

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NumberRequest {
    bytes: Wire,
    name: String,
    #[serde(default)]
    pages: Option<String>,
    options: mt_core::engine::pdf::PageNumberOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NumberResponse {
    output_path: String,
    size: u64,
    pages_numbered: u32,
    total_pages: u32,
}

#[tauri::command]
async fn number_pages(
    state: State<'_, AppState>,
    request: NumberRequest,
) -> Result<NumberResponse, String> {
    let started = Instant::now();
    let total = mt_core::engine::pdf::page_count(&request.bytes).map_err(|e| e.to_string())?;

    let selection = match request.pages.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(spec) => Some(
            mt_core::engine::pdf::PageSelection::parse(spec, total).map_err(|e| e.to_string())?,
        ),
        None => None,
    };

    let (output, numbered) = mt_core::engine::pdf::add_page_numbers(
        &request.bytes,
        selection.as_ref(),
        &request.options,
    )
    .map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &output)?;

    let _ = remember(
        &state,
        Recorded {
            tool: "page-numbers",
            recipe: serde_json::json!({
                "tool": "page-numbers",
                "pages": request.pages,
                "options": request.options,
            }),
            inputs: vec![(request.name.clone(), request.bytes.as_slice())],
            outputs: vec![(path.clone(), output.as_slice())],
            summary: format!("numbered {numbered} of {total} pages"),
            duration_ms: started.elapsed().as_millis() as i64,
        },
    );

    Ok(NumberResponse {
        output_path: path.display().to_string(),
        size: output.len() as u64,
        pages_numbered: numbered,
        total_pages: total,
    })
}

/* ---------- passwords and permissions ---------- */

// These two requests carry passwords, so they deliberately don't derive Debug:
// nothing should be able to print one into a log by accident.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProtectRequest {
    bytes: Wire,
    name: String,
    settings: mt_core::engine::pdf::Protection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnlockRequest {
    bytes: Wire,
    name: String,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecurityInfoDto {
    #[serde(flatten)]
    info: mt_core::engine::pdf::SecurityInfo,
    /// The same thing in a sentence, for the panel.
    summary: String,
}

impl From<mt_core::engine::pdf::SecurityInfo> for SecurityInfoDto {
    fn from(info: mt_core::engine::pdf::SecurityInfo) -> Self {
        let summary = info.summary();
        SecurityInfoDto { info, summary }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecurityResponse {
    output_path: String,
    size: u64,
    info: SecurityInfoDto,
    /// How the document was opened, for unlock only.
    #[serde(skip_serializing_if = "Option::is_none")]
    unlocked_by: Option<String>,
}

#[tauri::command]
async fn pdf_security(bytes: Wire) -> Result<SecurityInfoDto, String> {
    mt_core::engine::pdf::inspect_security(&bytes)
        .map(SecurityInfoDto::from)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn protect_pdf(
    state: State<'_, AppState>,
    request: ProtectRequest,
) -> Result<SecurityResponse, String> {
    let protected = mt_core::engine::pdf::protect(&request.bytes, &request.settings)
        .map_err(|e| e.to_string())?;
    let info = mt_core::engine::pdf::inspect_security(&protected).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &protected)?;

    // Deliberately not recorded in history. Keeping a copy of a document
    // someone just put a password on — or the unprotected version of one they
    // unlocked — in a local store they didn't ask about is a nasty surprise.
    Ok(SecurityResponse {
        output_path: path.display().to_string(),
        size: protected.len() as u64,
        info: info.into(),
        unlocked_by: None,
    })
}

#[tauri::command]
async fn unlock_pdf(
    state: State<'_, AppState>,
    request: UnlockRequest,
) -> Result<SecurityResponse, String> {
    let (opened, kind) = mt_core::engine::pdf::unlock(&request.bytes, request.password.as_deref())
        .map_err(|e| e.to_string())?;
    let info = mt_core::engine::pdf::inspect_security(&opened).map_err(|e| e.to_string())?;
    let path = write_output(&state, &request.name, "pdf", &opened)?;

    Ok(SecurityResponse {
        output_path: path.display().to_string(),
        size: opened.len() as u64,
        info: info.into(),
        unlocked_by: Some(
            match kind {
                mt_core::engine::pdf::UnlockKind::RestrictionsOnly => "restrictions_only",
                mt_core::engine::pdf::UnlockKind::WithPassword => "password",
            }
            .into(),
        ),
    })
}

/// Write a result, and hand a copy to the rest of the phone.
///
/// The file itself goes to the app's own directory, which is what everything
/// else here holds on to: history records it, the share sheet reads it, and a
/// tidy-up measures it. Nothing outside Kitbox can open that directory,
/// though, so a second copy is published to MediaStore - Pictures/Kitbox for
/// images, Download/Kitbox for documents - and that is the one that turns up
/// in Gallery and in Files without anyone being asked for a permission.
///
/// Two copies of a finished file is one more than ideal and is the honest
/// cost of leaving every path-shaped thing in this shell working. Sweeping
/// the internal directory once a file is published is the obvious next move
/// and is a change to how Android storage is modelled, not a line here.
fn write_output(
    state: &State<'_, AppState>,
    name: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let path = unique_path(&state.output_dir, name, ext).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;

    // Reported and dropped. The conversion succeeded, the result is in
    // history and can still be shared, and failing the work the person asked
    // for because a copy could not be filed would be the wrong trade.
    match publish_file(&path) {
        // Not "in your gallery": a PDF goes to Download, where Gallery will
        // never show it. The Kotlin side's own line names the folder.
        Ok(Some(settled)) => println!("kitbox: {settled} is where other apps can see it"),
        Ok(None) => {}
        Err(e) => eprintln!("kitbox: {} could not be published: {e}", file_name(&path)),
    }

    Ok(path)
}

#[tauri::command]
fn recent_history(state: State<'_, AppState>, limit: u32) -> Result<Vec<HistoryEntry>, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    let rows = store.recent_outputs(limit).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let last = store.lineage(&r.hash).ok().and_then(|chain| chain.last().cloned());
            HistoryEntry {
                hash: r.hash,
                name: r.name,
                kind: r.kind,
                size: r.size,
                created_at: r.created_at,
                summary: last.as_ref().map(|j| j.summary.clone()),
                // Worked out here rather than in the screen: whether a job can
                // be replayed depends on what was recorded, which is this
                // side's business.
                replay: last.as_ref().map(|j| recipe::inspect(&j.recipe)),
                tool: last.map(|j| j.tool),
                pinned: r.pinned,
                width: r.width,
                height: r.height,
                pages: r.pages,
                thumb_hash: r.thumb_hash,
            }
        })
        .collect())
}

/// The stored thumbnail for a history entry, as a data URL.
///
/// Kept as a separate call so the gallery listing stays small: a page of
/// entries is a few hundred bytes, and the pictures arrive as they are needed.
#[tauri::command]
async fn history_thumbnail(
    state: State<'_, AppState>,
    hash: String,
) -> Result<Option<String>, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    match store.read(&hash) {
        Ok(bytes) => Ok(Some(data_url(FileKind::Jpeg, &bytes))),
        // A thumbnail that has been forgotten is not an error worth surfacing.
        Err(_) => Ok(None),
    }
}

#[tauri::command]
fn storage_usage(state: State<'_, AppState>) -> Result<UsageResponse, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;
    let u = store.usage().map_err(|e| e.to_string())?;
    Ok(UsageResponse { files: u.files, bytes: u.bytes, jobs: u.jobs })
}

#[tauri::command]
fn output_folder(state: State<'_, AppState>) -> String {
    state.output_dir.display().to_string()
}

/// One piece of finished work, as history should remember it.
///
/// Every tool records through here so the gallery sees all of them, not just
/// compression. Inputs are kept as well as outputs, which is what makes the
/// lineage view possible — and what makes "I already prepared that file last
/// month" a lookup instead of a redo.
struct Recorded<'a> {
    tool: &'a str,
    /// Enough to replay the operation later.
    recipe: serde_json::Value,
    /// Everything that went in. Lineage chains to the first.
    inputs: Vec<(String, &'a [u8])>,
    /// Everything that came out, with where it was written.
    outputs: Vec<(PathBuf, &'a [u8])>,
    summary: String,
    duration_ms: i64,
}

/// Store the inputs, the outputs and a job row per output.
///
/// A failure here must never break the work the user actually asked for, so
/// callers discard the error rather than surfacing it: a missing history entry
/// is a nuisance, a failed conversion is not.
/// Keep every output, but record the run as a single job.
///
/// `remember` writes one row per output, which is right for a tool that makes
/// one file and wrong for one that makes forty: a batch would fill the gallery
/// with identical rows and bury everything else. The files are all stored, so
/// nothing is lost — only the job row is folded into one.
fn remember_run(state: &State<'_, AppState>, work: Recorded<'_>) -> Result<String, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;

    let mut anchor: Option<String> = None;
    for (path, bytes) in &work.outputs {
        let meta = describe_file(&file_name(path), bytes, Some(path.display().to_string()), &store);
        let record = store.put(bytes, meta).map_err(|e| e.to_string())?;
        anchor.get_or_insert(record.hash);
    }
    let anchor = anchor.ok_or("the run produced nothing to record")?;

    store
        .record_job(NewJob {
            tool: work.tool.to_string(),
            recipe: work.recipe.to_string(),
            // A batch has no single input to chain from; the summary carries
            // how many files there were.
            input_hash: String::new(),
            output_hash: anchor.clone(),
            summary: work.summary.clone(),
            duration_ms: work.duration_ms,
        })
        .map_err(|e| e.to_string())?;

    Ok(anchor)
}

fn remember(state: &State<'_, AppState>, work: Recorded<'_>) -> Result<Vec<String>, String> {
    let store = state.store.lock().map_err(|_| "history is busy")?;

    let mut input_hashes = Vec::new();
    for (name, bytes) in &work.inputs {
        let record = store
            .put(bytes, describe_file(name, bytes, None, &store))
            .map_err(|e| e.to_string())?;
        input_hashes.push(record.hash);
    }
    // Something has to anchor the chain; with several inputs the first is it,
    // and the summary says how many there were.
    let anchor = input_hashes.first().cloned().unwrap_or_default();

    let mut output_hashes = Vec::new();
    for (path, bytes) in &work.outputs {
        let meta = describe_file(&file_name(path), bytes, Some(path.display().to_string()), &store);
        let record = store.put(bytes, meta).map_err(|e| e.to_string())?;
        store
            .record_job(NewJob {
                tool: work.tool.to_string(),
                recipe: work.recipe.to_string(),
                input_hash: anchor.clone(),
                output_hash: record.hash.clone(),
                summary: work.summary.clone(),
                duration_ms: work.duration_ms,
            })
            .map_err(|e| e.to_string())?;
        output_hashes.push(record.hash);
    }

    Ok(output_hashes)
}

/// Metadata for a stored file, including a thumbnail where one can be made.
///
/// Without this the gallery is a list of filenames, which is no use for finding
/// the photo you prepared for a form three weeks ago.
fn describe_file(name: &str, bytes: &[u8], source_path: Option<String>, store: &Store) -> FileMeta {
    let kind = FileKind::sniff(bytes);
    let mut meta = FileMeta {
        name: name.to_string(),
        kind: kind.extension().into(),
        source_path,
        ..Default::default()
    };

    if kind == FileKind::Pdf {
        meta.pages = mt_core::engine::pdf::page_count(bytes).ok();
    } else if kind.is_image() {
        // Header only — decoding a 12-megapixel photo just for its dimensions
        // would be wasteful.
        if let Ok(reader) =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
        {
            if let Ok((w, h)) = reader.into_dimensions() {
                meta.width = Some(w);
                meta.height = Some(h);
            }
        }
    }

    if let Some(thumb) = make_thumbnail(bytes, kind) {
        if let Ok(record) = store.put(
            &thumb,
            FileMeta { name: format!("{name}.thumb"), kind: "jpeg".into(), ..Default::default() },
        ) {
            meta.thumb_hash = Some(record.hash);
        }
    }

    meta
}

const THUMB_PX: u32 = 320;

/// A small JPEG for the gallery grid, or `None` when there's nothing to show —
/// a text-only PDF has no picture to make without a renderer.
fn make_thumbnail(bytes: &[u8], kind: FileKind) -> Option<Vec<u8>> {
    if kind == FileKind::Pdf {
        return mt_core::engine::pdf::page_preview(bytes, 1, THUMB_PX).ok().flatten();
    }
    if !kind.is_image() {
        return None;
    }
    let image = image::load_from_memory(bytes).ok()?;
    let scaled = if image.width().max(image.height()) > THUMB_PX {
        image.resize(THUMB_PX, THUMB_PX, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    mt_core::engine::pdf::images::encode_jpeg_for_pdf(&scaled, 72, false).ok()
}

fn data_url(kind: FileKind, bytes: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:{};base64,{}", kind.mime(), b64)
}

fn file_name(path: &Path) -> String {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string()
}

/// `photo-kitbox.jpg`, then `photo-kitbox-2.jpg`, and so on. Overwriting a file
/// the user compressed five minutes ago would be a nasty surprise.
fn unique_path(dir: &Path, source_name: &str, ext: &str) -> std::io::Result<PathBuf> {
    let stem =
        Path::new(source_name).file_stem().and_then(|s| s.to_str()).unwrap_or("image").to_string();
    let mut candidate = dir.join(format!("{stem}-kitbox.{ext}"));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}-kitbox-{n}.{ext}"));
        n += 1;
        if n > 9999 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "too many files with that name",
            ));
        }
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact payload `ui/src/lib/bridge.ts` sends. If either side drifts,
    /// this fails here rather than silently at runtime in the window.
    #[test]
    fn deserialises_the_request_the_ui_sends() {
        let json = r#"{
            "bytes": [255, 216, 255],
            "name": "application-photo.jpg",
            "target": { "kind": "range", "value": { "min": 50000, "max": 100000 } },
            "bias": "keep_sharp",
            "format": "keep",
            "stripMetadata": true,
            "exact": { "width": 200, "height": 230 }
        }"#;
        let req: CompressRequest = serde_json::from_str(json).expect("request shape");
        assert_eq!(req.name, "application-photo.jpg");
        assert_eq!(req.target.min_bytes(), 50_000);
        assert_eq!(req.target.max_bytes(), 100_000);
        assert_eq!(req.bias, Bias::KeepSharp);
        assert_eq!(req.format, OutputFormat::Keep);
        assert!(req.strip_metadata);
        let exact = req.exact.expect("exact dimensions");
        assert_eq!((exact.width, exact.height), (200, 230));
    }

    #[test]
    fn target_variants_all_cross_the_bridge() {
        for (json, min, max) in [
            (r#"{"kind":"at_most","value":100000}"#, 0u64, 100_000u64),
            (r#"{"kind":"range","value":{"min":20000,"max":50000}}"#, 20_000, 50_000),
            (r#"{"kind":"approx","value":{"bytes":100000,"tol":0.1}}"#, 90_000, 110_000),
        ] {
            let t: SizeTarget = serde_json::from_str(json).expect(json);
            assert_eq!(t.min_bytes(), min, "{json}");
            assert_eq!(t.max_bytes(), max, "{json}");
        }
    }

    #[test]
    fn response_uses_the_keys_the_ui_reads() {
        let res = CompressResponse {
            status: "hit".into(),
            name: "a.jpg".into(),
            original_size: 1000,
            size: 100,
            knob: "quality 68".into(),
            score: Some(0.98),
            probes: 5,
            elapsed_ms: 42,
            output_path: Some("C:/x/a-kitbox.jpg".into()),
            ..Default::default()
        };
        let v: serde_json::Value = serde_json::to_value(&res).unwrap();
        for key in [
            "status",
            "name",
            "originalSize",
            "size",
            "knob",
            "score",
            "probes",
            "elapsedMs",
            "outputPath",
        ] {
            assert!(v.get(key).is_some(), "missing {key} in {v}");
        }
        // Absent fields are omitted rather than sent as null, so the optional
        // chaining on the TypeScript side behaves.
        assert!(v.get("why").is_none());
    }

    #[test]
    fn pdf_options_cross_the_bridge() {
        let json = r#"{
            "bytes": [37, 80, 68, 70],
            "name": "scan.pdf",
            "target": { "kind": "at_most", "value": 100000 },
            "bias": "keep_sharp",
            "format": "keep",
            "stripMetadata": true,
            "allowGrayscale": true,
            "minDpi": 96
        }"#;
        let req: CompressRequest = serde_json::from_str(json).expect("pdf request shape");
        assert!(req.allow_grayscale);
        assert_eq!(req.min_dpi, Some(96));
        // Image requests omit them entirely and must still parse.
        let without = r#"{
            "bytes": [], "name": "a.jpg",
            "target": { "kind": "at_most", "value": 1 },
            "bias": "balanced", "format": "jpeg", "stripMetadata": false
        }"#;
        let req: CompressRequest = serde_json::from_str(without).expect("image request shape");
        assert!(!req.allow_grayscale);
        assert_eq!(req.min_dpi, None);
    }

    #[test]
    fn the_inspector_report_reaches_the_ui_intact() {
        // A real PDF, inspected and shaped for the UI.
        let pdf = sample_pdf();
        let report = mt_core::engine::pdf::inspect(&pdf).expect("inspect");
        let dto = ReportDto::from(&report);
        let v = serde_json::to_value(&dto).unwrap();
        for key in [
            "pages",
            "totalBytes",
            "imageBytes",
            "fontBytes",
            "contentBytes",
            "metadataBytes",
            "otherBytes",
            "kind",
            "headline",
            "images",
        ] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        assert_eq!(v["pages"], 1);
        assert_eq!(v["kind"], "scan");
        let image = &v["images"][0];
        assert!(image["dpi"].as_f64().unwrap() > 1.0, "DPI should be resolved");
        assert_eq!(image["recompressible"], true);
    }

    /// A one-page PDF holding a single JPEG, built without pulling in the
    /// core's test-only helpers.
    fn sample_pdf() -> Vec<u8> {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Document, Object, Stream};

        let mut rgb = image::RgbImage::new(600, 800);
        for (x, y, p) in rgb.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 255) as u8, (y % 255) as u8, 128]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode_image(&rgb)
            .unwrap();

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let image_id = doc.add_object(
            Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 600i64, "Height" => 800i64,
                    "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8i64,
                    "Filter" => "DCTDecode",
                },
                jpeg,
            )
            .with_compression(false),
        );
        let content = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        Object::Real(612.0),
                        Object::Real(0.0),
                        Object::Real(0.0),
                        Object::Real(792.0),
                        Object::Real(0.0),
                        Object::Real(0.0),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(b"Im0".to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1i64,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc.compress();
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn page_operations_cross_the_bridge() {
        let json = r#"{
            "bytes": [37, 80, 68, 70],
            "name": "scan.pdf",
            "ops": [
                { "page": 3, "rotate": 90 },
                { "page": 1, "rotate": 0 },
                { "page": 1, "rotate": 180 }
            ]
        }"#;
        let req: ApplyPagesRequest = serde_json::from_str(json).expect("apply shape");
        assert_eq!(req.ops.len(), 3);
        assert_eq!(req.ops[0], PageOp { page: 3, rotate: 90 });
        // A page may legitimately appear twice — that duplicates it.
        assert_eq!(req.ops[2].page, 1);
    }

    #[test]
    fn split_modes_cross_the_bridge() {
        let every_page: SplitMode =
            serde_json::from_str(r#"{"kind":"every_page"}"#).expect("every_page");
        assert_eq!(every_page, SplitMode::EveryPage);

        let every_n: SplitMode =
            serde_json::from_str(r#"{"kind":"every_n","value":3}"#).expect("every_n");
        assert_eq!(every_n, SplitMode::EveryN(3));

        let ranges: SplitMode =
            serde_json::from_str(r#"{"kind":"ranges","value":[[1,3],[5,8]]}"#).expect("ranges");
        assert_eq!(ranges, SplitMode::Ranges(vec![(1, 3), (5, 8)]));
    }

    #[test]
    fn page_summaries_reach_the_ui_as_camel_case() {
        let pdf = sample_pdf();
        let pages = mt_core::engine::pdf::page_summaries(&pdf).unwrap();
        let v = serde_json::to_value(&pages).unwrap();
        let first = &v[0];
        for key in ["number", "widthPt", "heightPt", "rotation", "label", "hasPreview"] {
            assert!(first.get(key).is_some(), "missing {key} in {first}");
        }
        assert_eq!(first["number"], 1);
        assert_eq!(first["hasPreview"], true, "a full-page scan should be previewable");
    }

    /// Every `invoke("...")` in the UI must name a command this crate
    /// registers.
    ///
    /// This is the one failure the other tests can't see: the request and
    /// response shapes can be perfect and the call still goes nowhere because
    /// the name was renamed on one side only. It shows up as a dead button in
    /// the window, which is exactly the thing that is awkward to catch by hand.
    /// Both lists are parsed from source, so neither can drift.
    /// The window has to load the frontend from inside the binary.
    ///
    /// Tauri sets `cfg(dev)` to the opposite of the `custom-protocol`
    /// feature. Without that feature a built app points at the dev server and
    /// opens a connection-refused page — and nothing about the build says so:
    /// it compiles, it launches, the process sits there looking healthy.
    /// Checking that a process exists is not checking that the app works, so
    /// the build checks it instead.
    #[test]
    // Constant by design: the whole point is that this cannot be true in a
    // release build, and the assertion is what says so at build time.
    #[allow(clippy::assertions_on_constants)]
    fn a_built_app_embeds_its_frontend_rather_than_asking_for_a_dev_server() {
        assert!(
            !cfg!(dev),
            "this build points the window at the dev server. Build with the \
             custom-protocol feature (it is on by default), which is what \
             `tools\\android-build.ps1` does."
        );
    }

    /* ---------- the screens built while the app shell was broken ----------
     *
     * Every screen below was typechecked but never once run, because a build
     * mistake meant the window loaded a dev server that wasn't there. The
     * TypeScript side proves nothing about these: `invoke` takes a plain
     * object, serde reads it with its own rules, and a name that doesn't match
     * is not an error — the field is simply dropped and takes its default.
     * A setting that silently does nothing is the result.
     *
     * So each of these pins the literal JSON the bridge builds against the
     * type that receives it, and the response keys against what the screen
     * reads back.
     */

    #[test]
    fn the_redaction_screen_can_ask_for_a_case_sensitive_match() {
        // This is the one that was broken. `rename_all = "snake_case"` on an
        // enum renames its *variants*, not the fields inside them, so the
        // `matchCase` the screen sends found no home and the `#[serde(default)]`
        // quietly supplied `false`. Ticking "Match capitals exactly" did
        // nothing at all, and nothing anywhere said so.
        let json = r#"{
            "targets": [
                { "kind": "text", "needle": "Secret", "matchCase": true },
                { "kind": "area", "page": 2, "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.05 }
            ],
            "drawBoxes": true,
            "boxColour": [0, 0, 0],
            "stripExtras": true
        }"#;
        let options: mt_core::engine::pdf::RedactOptions =
            serde_json::from_str(json).expect("redaction options");

        assert_eq!(options.targets.len(), 2);
        match &options.targets[0] {
            mt_core::engine::pdf::RedactTarget::Text { needle, match_case } => {
                assert_eq!(needle, "Secret");
                assert!(match_case, "the screen asked for a case-sensitive match");
            }
            other => panic!("expected a text target, got {other:?}"),
        }
        match &options.targets[1] {
            mt_core::engine::pdf::RedactTarget::Area { page, width, .. } => {
                assert_eq!(*page, 2);
                assert!((width - 0.3).abs() < 1e-6);
            }
            other => panic!("expected an area target, got {other:?}"),
        }
        assert!(options.draw_boxes);
        assert!(options.strip_extras);
    }

    #[test]
    fn the_scan_screen_sends_options_the_core_understands() {
        let json = r#"{ "mode": "document", "detectEdges": true, "strength": 0.6 }"#;
        let options: mt_core::engine::image::ScanOptions =
            serde_json::from_str(json).expect("scan options");
        assert_eq!(options.mode, mt_core::engine::image::ScanMode::Document);
        assert!(options.detect_edges, "the edge-finding switch has to arrive");
        assert!((options.strength - 0.6).abs() < 1e-6);

        // And the other two looks the screen offers.
        for (sent, expected) in [
            ("colour", mt_core::engine::image::ScanMode::Colour),
            ("greyscale", mt_core::engine::image::ScanMode::Greyscale),
        ] {
            let json = format!(r#"{{ "mode": "{sent}", "detectEdges": false, "strength": 0.5 }}"#);
            let options: mt_core::engine::image::ScanOptions =
                serde_json::from_str(&json).expect("scan options");
            assert_eq!(options.mode, expected);
            assert!(!options.detect_edges);
        }
    }

    #[test]
    fn the_signing_screen_sends_spots_and_a_caption() {
        let json = r#"{
            "spots": [{ "page": 1, "x": 0.3, "y": 0.85, "width": 0.28 }],
            "caption": {
                "text": "Signed {date}",
                "date": "12 November 2026",
                "size": 9,
                "colour": [45, 45, 54]
            }
        }"#;
        let options: mt_core::engine::pdf::SignOptions =
            serde_json::from_str(json).expect("sign options");
        assert_eq!(options.spots.len(), 1);
        assert_eq!(options.spots[0].page, 1);
        assert!((options.spots[0].width - 0.28).abs() < 1e-6);
        let caption = options.caption.expect("the caption should arrive");
        assert_eq!(caption.date, "12 November 2026");

        // The screen sends null when the box is unticked.
        let bare =
            r#"{ "spots": [{ "page": 2, "x": 0.5, "y": 0.5, "width": 0.2 }], "caption": null }"#;
        let options: mt_core::engine::pdf::SignOptions =
            serde_json::from_str(bare).expect("sign options without a caption");
        assert!(options.caption.is_none());
    }

    #[test]
    fn the_signature_cutout_options_cross_intact() {
        let json = r#"{ "ink": "blue", "strength": 0.5, "trim": true }"#;
        let options: mt_core::engine::image::SignatureOptions =
            serde_json::from_str(json).expect("signature options");
        assert_eq!(options.ink, mt_core::engine::image::InkColour::Blue);
        assert!(options.trim);
    }

    #[test]
    fn the_form_screen_sends_values_by_field_name() {
        let json = r#"{
            "values": { "applicant_name": "A. Person", "agree": "yes" },
            "flatten": true
        }"#;
        let options: mt_core::engine::pdf::FillOptions =
            serde_json::from_str(json).expect("fill options");
        assert_eq!(options.values.get("applicant_name").map(String::as_str), Some("A. Person"));
        assert!(options.flatten, "the lock-in switch has to arrive");
    }

    #[test]
    fn every_mark_the_drawing_screen_can_make_crosses_the_bridge() {
        // The screen builds these seven shapes; each has to land as itself.
        let json = r#"{
            "marks": [
                { "page": 1, "x": 0.1, "y": 0.1, "width": 0.3, "height": 0.04,
                  "mark": { "kind": "highlight" },
                  "colour": [255, 213, 74], "lineWidth": 1.5, "opacity": 1 },
                { "page": 1, "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.06,
                  "mark": { "kind": "text", "text": "Approved", "size": 11 },
                  "colour": [194, 65, 12], "lineWidth": 1.5, "opacity": 1 },
                { "page": 1, "x": 0.1, "y": 0.3, "width": 0.2, "height": 0.03,
                  "mark": { "kind": "whiteout" },
                  "colour": [32, 32, 38], "lineWidth": 1.5, "opacity": 1 },
                { "page": 1, "x": 0.1, "y": 0.4, "width": 0.2, "height": 0.1,
                  "mark": { "kind": "rectangle", "filled": false },
                  "colour": [29, 78, 216], "lineWidth": 2, "opacity": 1 },
                { "page": 1, "x": 0.1, "y": 0.5, "width": 0.2, "height": 0.1,
                  "mark": { "kind": "ellipse", "filled": false },
                  "colour": [15, 118, 110], "lineWidth": 2, "opacity": 1 },
                { "page": 1, "x": 0.1, "y": 0.6, "width": 0.2, "height": 0.1,
                  "mark": { "kind": "line", "arrow": true },
                  "colour": [179, 38, 30], "lineWidth": 2, "opacity": 1 },
                { "page": 1, "x": 0, "y": 0, "width": 1, "height": 1,
                  "mark": { "kind": "ink", "points": [[0.1, 0.1], [0.2, 0.2], [0.3, 0.15]] },
                  "colour": [32, 32, 38], "lineWidth": 2, "opacity": 1 }
            ]
        }"#;
        let options: mt_core::engine::pdf::AnnotateOptions =
            serde_json::from_str(json).expect("annotate options");
        assert_eq!(options.marks.len(), 7);

        use mt_core::engine::pdf::AnnotationMark as Mark;
        assert!(matches!(options.marks[0].mark, Mark::Highlight));
        match &options.marks[1].mark {
            Mark::Text { text, size } => {
                assert_eq!(text, "Approved");
                assert!((size - 11.0).abs() < 1e-6);
            }
            other => panic!("expected text, got {other:?}"),
        }
        assert!(matches!(options.marks[2].mark, Mark::Whiteout));
        assert!(matches!(options.marks[3].mark, Mark::Rectangle { filled: false }));
        assert!(matches!(options.marks[4].mark, Mark::Ellipse { filled: false }));
        assert!(matches!(options.marks[5].mark, Mark::Line { arrow: true }));
        match &options.marks[6].mark {
            Mark::Ink { points } => assert_eq!(points.len(), 3),
            other => panic!("expected ink, got {other:?}"),
        }

        // The stroke width is the one camelCase field here.
        assert!((options.marks[3].line_width - 2.0).abs() < 1e-6);
    }

    #[test]
    fn the_ocr_screen_sends_its_switches() {
        let json = r#"{ "pages": null, "skipPagesWithText": false, "maxPx": 2000 }"#;
        let options: mt_core::engine::pdf::OcrOptions =
            serde_json::from_str(json).expect("ocr options");
        assert!(
            !options.skip_pages_with_text,
            "'read every page' has to actually turn the skipping off"
        );
        assert_eq!(options.max_px, 2000);
        assert!(options.pages.is_none());
    }

    #[test]
    fn the_screens_read_the_keys_the_responses_actually_carry() {
        // Serialising the other way: a renamed field here shows up as
        // `undefined` in the screen, which renders as a blank or a crash
        // rather than an error anyone can act on.
        let redact = serde_json::to_value(RedactResponse {
            output_path: "out.pdf".into(),
            pages_changed: vec![1],
            glyphs_removed: 20,
            images_edited: 1,
            annotations_removed: 0,
            verified: true,
            leaks: Vec::new(),
            warnings: Vec::new(),
            note: "n".into(),
            size: 10,
        })
        .unwrap();
        for key in [
            "outputPath",
            "pagesChanged",
            "glyphsRemoved",
            "imagesEdited",
            "annotationsRemoved",
            "verified",
            "leaks",
            "warnings",
            "note",
            "size",
        ] {
            assert!(redact.get(key).is_some(), "the redaction screen reads '{key}'");
        }

        let sign = serde_json::to_value(SignResponse {
            output_path: "out.pdf".into(),
            pages_signed: vec![1],
            placements: 1,
            size: 10,
            note: "n".into(),
            warnings: Vec::new(),
        })
        .unwrap();
        for key in ["outputPath", "pagesSigned", "placements", "size", "note", "warnings"] {
            assert!(sign.get(key).is_some(), "the signing screen reads '{key}'");
        }

        let fill = serde_json::to_value(FillFormResponse {
            output_path: "out.pdf".into(),
            filled: vec!["a".into()],
            unknown: Vec::new(),
            read_only: Vec::new(),
            still_required: Vec::new(),
            flattened: true,
            warnings: Vec::new(),
            size: 10,
        })
        .unwrap();
        for key in
            ["outputPath", "filled", "unknown", "readOnly", "stillRequired", "flattened", "size"]
        {
            assert!(fill.get(key).is_some(), "the form screen reads '{key}'");
        }

        let scan = serde_json::to_value(ScanResponse {
            output_path: "out.pdf".into(),
            pages: 2,
            flattened: 1,
            whole_frame: vec![2],
            size: 10,
            note: None,
        })
        .unwrap();
        for key in ["outputPath", "pages", "flattened", "wholeFrame", "size"] {
            assert!(scan.get(key).is_some(), "the scan screen reads '{key}'");
        }

        let annotate = serde_json::to_value(AnnotateResponse {
            output_path: "out.pdf".into(),
            drawn: 3,
            pages_changed: vec![1],
            warnings: Vec::new(),
            note: "n".into(),
            size: 10,
        })
        .unwrap();
        for key in ["outputPath", "drawn", "pagesChanged", "warnings", "note", "size"] {
            assert!(annotate.get(key).is_some(), "the drawing screen reads '{key}'");
        }

        let ocr = serde_json::to_value(OcrResponse {
            output_path: Some("out.pdf".into()),
            pages: Vec::new(),
            pages_read: vec![1],
            pages_with_text: Vec::new(),
            pages_not_readable: Vec::new(),
            words: 41,
            note: "n".into(),
            warnings: Vec::new(),
            size: 10,
        })
        .unwrap();
        for key in
            ["outputPath", "pages", "pagesRead", "pagesWithText", "pagesNotReadable", "words"]
        {
            assert!(ocr.get(key).is_some(), "the OCR screen reads '{key}'");
        }

        let models = serde_json::to_value(ModelStatus {
            ready: false,
            bytes: 12_212_656,
            folder: "C:/models".into(),
            sources: vec!["https://example".into()],
        })
        .unwrap();
        for key in ["ready", "bytes", "folder", "sources"] {
            assert!(models.get(key).is_some(), "the OCR screen reads '{key}'");
        }
    }

    #[test]
    fn a_signature_preview_carries_what_the_screen_draws() {
        let preview = serde_json::to_value(SignaturePreview {
            image: "data:image/png;base64,AAA".into(),
            found_ink: true,
            width: 824,
            height: 270,
            coverage: 0.035,
            note: None,
        })
        .unwrap();
        for key in ["image", "foundInk", "width", "height", "coverage"] {
            assert!(preview.get(key).is_some(), "the signing screen reads '{key}'");
        }
        // `note` is skipped when empty, which the screen handles as optional.
        assert!(preview.get("note").is_none());

        let scan = serde_json::to_value(ScanPreview {
            image: "data:image/jpeg;base64,AAA".into(),
            edges_found: false,
            width: 100,
            height: 200,
        })
        .unwrap();
        for key in ["image", "edgesFound", "width", "height"] {
            assert!(scan.get(key).is_some(), "the scan screen reads '{key}'");
        }
    }

    #[test]
    fn a_form_field_reaches_the_screen_with_everything_it_renders() {
        let field = serde_json::to_value(mt_core::engine::pdf::Field {
            name: "applicant_name".into(),
            label: Some("Full name".into()),
            kind: mt_core::engine::pdf::FieldKind::Text,
            value: None,
            options: Vec::new(),
            required: true,
            read_only: false,
            max_length: Some(40),
            pages: vec![1],
        })
        .unwrap();
        for key in
            ["name", "label", "kind", "options", "required", "readOnly", "maxLength", "pages"]
        {
            assert!(field.get(key).is_some(), "the form screen reads '{key}'");
        }
        assert_eq!(field.get("kind").and_then(|v| v.as_str()), Some("text"));
    }

    /// The build target has to be a WebView the oldest allowed phone has.
    ///
    /// These two numbers live in different files in different languages and
    /// have no reason to be read together, which is how they drifted: Vite
    /// targeted `chrome110` while the manifest said `minSdk = 29`, and
    /// Android 10 shipped WebView 74. The bundle used `??`, Chrome 74 could
    /// not parse it, and the app opened a blank window with a correct title
    /// and nothing in logcat — the worst shape a bug can have.
    ///
    /// This cannot check that the code only calls APIs that old WebView has;
    /// nothing cheap can. It checks the part that silently went wrong.
    #[test]
    fn the_build_targets_a_webview_the_oldest_phone_actually_has() {
        // What each Android release shipped with, before Play updated it.
        const SHIPPED_WITH: &[(u32, u32)] =
            &[(29, 74), (30, 83), (31, 93), (32, 98), (33, 107), (34, 117)];

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let gradle_path = root.join("gen/android/app/build.gradle.kts");
        let vite_path = root.join("../../../ui/vite.config.ts");
        let (Ok(gradle), Ok(vite)) =
            (std::fs::read_to_string(&gradle_path), std::fs::read_to_string(&vite_path))
        else {
            eprintln!("skipping: need both {} and {}", gradle_path.display(), vite_path.display());
            return;
        };

        let min_sdk: u32 = gradle
            .split("minSdk")
            .nth(1)
            .and_then(|rest| rest.split('\n').next())
            .and_then(|line| line.trim_start_matches([' ', '=']).trim().parse().ok())
            .expect("minSdk in build.gradle.kts");

        let target: u32 = vite
            .split("target:")
            .nth(1)
            .and_then(|rest| rest.split('"').nth(1))
            .and_then(|value| value.strip_prefix("chrome").map(str::to_owned))
            .and_then(|n| n.parse().ok())
            .expect("a `target: \"chromeNN\"` in vite.config.ts");

        let shipped = SHIPPED_WITH
            .iter()
            .find(|(sdk, _)| *sdk == min_sdk)
            .map(|(_, chrome)| *chrome)
            .unwrap_or_else(|| {
                panic!(
                    "minSdk is {min_sdk} and this test does not know what WebView that
                        shipped with — add it to SHIPPED_WITH"
                )
            });

        assert!(
            target <= shipped,
            "the frontend is built for Chrome {target}, but minSdk {min_sdk} phones can have \
             WebView {shipped}. The bundle will not parse there and the app will open a blank \
             window. Either lower the Vite target or raise minSdk."
        );
    }

    #[test]
    fn every_command_the_ui_calls_is_registered() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bridge_path = root.join("../../../ui/src/lib/bridge.ts");
        let Ok(bridge) = std::fs::read_to_string(&bridge_path) else {
            // The crate must still build and test without the UI checked out.
            eprintln!("skipping: no UI at {}", bridge_path.display());
            return;
        };
        let lib = source_of(&root.join("src/lib.rs"));

        let called = invoked_commands(&bridge);
        assert!(!called.is_empty(), "found no invoke() calls — the parser is wrong");
        let registered = registered_commands(&lib);
        assert!(!registered.is_empty(), "found no handlers — the parser is wrong");

        for command in &called {
            assert!(
                registered.contains(command),
                "the UI calls '{command}' but it is not in generate_handler!; registered: {registered:?}"
            );
        }
    }

    /// Names passed to `invoke(...)`, including the generic form
    /// `invoke<Result>("name", …)`.
    fn invoked_commands(source: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = source;
        while let Some(at) = rest.find("invoke") {
            rest = &rest[at + "invoke".len()..];
            // Skip the generic parameters and whitespace to the opening quote,
            // but don't run past the call itself.
            let Some(open) = rest.find('"') else { break };
            if rest[..open].contains(';')
                || rest[..open].contains('\n') && !rest[..open].contains('(')
            {
                continue;
            }
            let after = &rest[open + 1..];
            let Some(close) = after.find('"') else { break };
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.push(name.to_string());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Names inside the `generate_handler!` list.
    fn registered_commands(source: &str) -> Vec<String> {
        // Assembled at runtime so this parser doesn't find its own source text
        // before the real macro call further down the file.
        let needle = concat!("generate", "_handler![");
        let Some(start) = source.find(needle) else { return Vec::new() };
        let body = &source[start + needle.len()..];
        let Some(end) = body.find(']') else { return Vec::new() };
        body[..end].split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    }

    fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        (dir, store)
    }

    fn sample_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut rgb = image::RgbImage::new(w, h);
        for (x, y, p) in rgb.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 255) as u8, (y % 255) as u8, 90]);
        }
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode_image(&rgb)
            .unwrap();
        out
    }

    #[test]
    fn stored_images_get_dimensions_and_a_thumbnail() {
        let (_dir, store) = temp_store();
        let bytes = sample_jpeg(1200, 800);
        let meta = describe_file("holiday.jpg", &bytes, None, &store);

        assert_eq!(meta.kind, "jpg");
        assert_eq!((meta.width, meta.height), (Some(1200), Some(800)));

        let hash = meta.thumb_hash.expect("an image should get a thumbnail");
        let thumb = image::load_from_memory(&store.read(&hash).unwrap()).unwrap();
        assert!(
            thumb.width().max(thumb.height()) <= THUMB_PX,
            "thumbnail should be small, got {}×{}",
            thumb.width(),
            thumb.height()
        );
    }

    #[test]
    fn stored_pdfs_get_a_page_count() {
        let (_dir, store) = temp_store();
        let meta = describe_file("scan.pdf", &sample_pdf(), None, &store);
        assert_eq!(meta.kind, "pdf");
        assert_eq!(meta.pages, Some(1));
        // The sample is a full-page scan, so it previews.
        assert!(meta.thumb_hash.is_some());
    }

    #[test]
    fn a_file_with_no_picture_simply_has_no_thumbnail() {
        // Not an image and not a PDF: nothing to show, and that must not be an
        // error — the entry still has to be stored.
        let (_dir, store) = temp_store();
        let meta = describe_file("notes.txt", b"just some text", None, &store);
        assert!(meta.thumb_hash.is_none());
        assert!(meta.width.is_none() && meta.pages.is_none());
        assert_eq!(meta.name, "notes.txt");
    }

    /// Every tool that writes a file should also record it. This walks the
    /// Everything a tool produces leaves by one door.
    ///
    /// `write_output` writes the file *and* hands a copy to MediaStore, so a
    /// tool that picks its own name in the output directory gets the file and
    /// silently skips the publishing. That is not hypothetical: compress -
    /// the most used tool in the app - did exactly this, and its results were
    /// the ones that never appeared in anyone's gallery.
    ///
    /// Reading the source rather than calling anything, because what is being
    /// checked is how the code is shaped, which no amount of running it would
    /// show.
    /// A file of this repository, with its line endings made uniform.
    ///
    /// Several tests below read source and look for a shape in it - the end
    /// of a function, a name inside a call. Git hands a Windows checkout CRLF
    /// and a Linux one LF, so a search for `"\n}\n"` matches on one machine
    /// and never on the other.
    ///
    /// That is not hypothetical. `no_tool_names_its_own_output_file` looked
    /// for exactly that and so took every command's body to run to the end of
    /// the file, which handed it `unique_path`'s own definition and failed on
    /// a tool that does nothing wrong. It passed here and failed on CI, on
    /// the first run this repository ever had.
    fn source_of(path: &Path) -> String {
        std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{} could not be read: {e}", path.display()))
            .replace("\r\n", "\n")
    }

    #[test]
    fn no_tool_names_its_own_output_file() {
        let source = source_of(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
        // Everything above the tests. This one quotes the attribute it splits
        // on, so reading itself it would find a command whose name is a
        // fragment of its own code.
        let source = source.split("#[cfg(test)]").next().expect("the source has a start");

        for block in source.split("#[tauri::command]").skip(1) {
            let name = block
                .split("fn ")
                .nth(1)
                .and_then(|rest| rest.split('(').next())
                .unwrap_or("")
                .trim()
                .to_string();
            // Only the function itself. Splitting leaves the last block
            // running to the end of the file, which hands it every helper
            // below it - including unique_path's own definition, and this
            // test, both of which would read as violations.
            let body = block.split("\n}\n").next().unwrap_or(block);
            assert!(
                !body.contains("unique_path("),
                "'{name}' picks its own name in the output directory; call write_output instead, \
                 or whatever it writes will never reach the gallery"
            );
        }
    }

    /// source looking for `write_output` calls that aren't accompanied by a
    /// `remember`, which is the way this regresses: a new tool gets added, the
    /// output lands on disk, and the gallery never hears about it.
    #[test]
    fn every_tool_that_writes_a_file_records_it() {
        let source = source_of(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));

        // Protect and unlock are deliberately excluded: keeping a copy of a
        // document someone just encrypted, or the open version of one they
        // unlocked, is a privacy problem rather than a feature.
        //
        // `batch_item` writes a file per call and is recorded by its partner
        // `batch_finish`, which is the point: a run of forty files is one
        // entry in the gallery, not forty. The assertion below still holds it
        // to that promise.
        let exempt = ["protect_pdf", "unlock_pdf", "batch_item"];

        for block in source.split("#[tauri::command]").skip(1) {
            let name = block
                .split("fn ")
                .nth(1)
                .and_then(|rest| rest.split('(').next())
                .unwrap_or("")
                .trim()
                .to_string();
            if !block.contains("write_output(") || exempt.contains(&name.as_str()) {
                continue;
            }
            // Either recorder counts: `remember` writes a row per output,
            // `remember_run` folds a whole run into one. What must never
            // happen is neither.
            assert!(
                block.contains("remember(") || block.contains("remember_run("),
                "'{name}' writes a file but never records it in history"
            );
        }

        // The one exemption that is a deferral rather than a refusal: if
        // nothing records the batch, the exemption above has quietly become a
        // hole.
        let finish =
            source.split("async fn batch_finish(").nth(1).expect("batch_finish still exists");
        assert!(
            finish.contains("remember_run("),
            "batch_item's outputs are recorded by batch_finish, and it no longer does"
        );
    }

    /// Every class Rust asks for by name is kept by the release build.
    ///
    /// Written because it had already gone wrong twice. R8 cannot see a call
    /// site that lives in a Rust string literal, so it renames the methods;
    /// the class itself survives, which makes it worse, because `loadClass`
    /// succeeds and the failure is a missing method at runtime in a release
    /// build only - the one build nobody developing this ever runs. The first
    /// time it was three classes, caught by reading the dex. The second time
    /// it was `Printing`, added with the HTML tools, caught by chance.
    #[test]
    fn every_class_rust_asks_for_is_kept_from_the_shredder() {
        let source = source_of(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"));
        let rules = source_of(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("gen/android/app/proguard-rules.pro"),
        );

        // Only the shell's own code, not the tests: this very test holds the
        // prefix it searches for, and matched itself the first time it ran.
        let shell = source.split("#[cfg(test)]").next().expect("source before the tests");

        let mut asked: Vec<&str> = shell
            .match_indices("\"com.kitbox.android.")
            .filter_map(|(at, _)| {
                let rest = &shell[at + 1..];
                let name = &rest[..rest.find('"')?];
                // A prefix with nothing after the dot is not a class.
                name.rsplit('.').next().filter(|last| !last.is_empty()).map(|_| name)
            })
            .collect();
        asked.sort_unstable();
        asked.dedup();
        // A canary rather than a count. `Publishing` is how every finished
        // file reaches the gallery, so if the scan above stops finding even
        // that, it has stopped watching anything and is only pretending.
        assert!(
            asked.contains(&"com.kitbox.android.Publishing"),
            "only found {asked:?}; the JNI lookup has changed shape and this test is no \
             longer reading it"
        );

        for class in asked {
            assert!(
                rules.contains(&format!("-keep class {class} ")),
                "Rust looks up '{class}' by name, and proguard-rules.pro does not keep it. \
                 A release build will rename its methods and fail at runtime."
            );
        }
    }

    /// The renderer's own numbers survive the trip back from Kotlin.
    ///
    /// These are what the warnings about a cut-off page are built from, so a
    /// parser that quietly returned nothing would turn "this holds the first
    /// 13000 pixels of 40000" into silence.
    #[test]
    fn the_renderers_numbers_come_back() {
        let got = Rendered::parse("/data/cache/shot-1.png\nwidth=1000\nheight=13000\nfull=40000")
            .expect("a path and three numbers");
        assert_eq!(got.path, "/data/cache/shot-1.png");
        assert_eq!(got.number("width"), 1000);
        assert_eq!(got.number("full"), 40_000);

        // A number nobody reported reads as zero rather than failing the
        // render, because the file is already written by then.
        assert_eq!(got.number("pages"), 0);

        // Windows line endings, in case the JNI string ever arrives with them.
        let crlf = Rendered::parse("/tmp/a.pdf\r\npages=7\r\nwanted=9\r\n").expect("parsed");
        assert_eq!(crlf.path, "/tmp/a.pdf");
        assert_eq!(crlf.number("wanted"), 9);

        // No path means no file, whatever else came back.
        assert!(Rendered::parse("").is_err());
        assert!(Rendered::parse("\nwidth=10").is_err());
    }

    #[test]
    fn output_names_never_overwrite() {
        let dir = std::env::temp_dir().join("kitbox-unique-test");
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_path(&dir, "photo.jpg", "jpg").unwrap();
        std::fs::write(&first, b"x").unwrap();
        let second = unique_path(&dir, "photo.jpg", "jpg").unwrap();
        assert_ne!(first, second);
        assert!(second.to_string_lossy().contains("photo-kitbox-2"));
        std::fs::remove_dir_all(&dir).ok();
    }
}

pub mod presets;
pub mod recipe;
pub mod retention;

/// Which tool a transform came from, so history distinguishes a resize from a
/// crop instead of lumping them together.
fn transform_name(op: &TransformOp) -> &'static str {
    match op {
        TransformOp::Resize(_) => "resize",
        TransformOp::Crop(_) | TransformOp::CropAspect(_) => "crop",
        TransformOp::Rotate { .. } => "rotate",
        TransformOp::Convert => "convert",
    }
}

/// Bound the thread pool before anything touches it.
///
/// Rayon defaults to one worker per core, which on a phone is a laptop's core
/// count with a fifth of the memory. The PDF route runs `par_iter` over page
/// images and each worker holds a decoded page, a Lanczos resize and an
/// encode buffer at once -- about 25 MB for A4 at 300 DPI. Eight of those is
/// 200 MB and a kill from the low-memory killer, which arrives as the app
/// simply vanishing.
///
/// This lives in the shell, not in `mt-core`: how much machine there is to
/// spend is a platform question, and the engine is not allowed to ask it.
fn cap_worker_threads() -> usize {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let threads = (cores / 2).clamp(2, 4);
    // A second call returns Err because the pool is already built. That is a
    // programming error rather than a runtime condition, but it must never
    // take the app down over something this cosmetic.
    let _ = rayon::ThreadPoolBuilder::new().num_threads(threads).build_global();
    threads
}

/// Compress a generated image to a size target, on the device, at startup.
///
/// Cheap, and it exercises the one thing worth knowing early: the decoder,
/// the JPEG encoder, the scoring and the solver loop, all compiled for this
/// CPU. If this line is wrong in the log, nothing above it is worth
/// debugging.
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
    let opts = CompressOptions { format: OutputFormat::Jpeg, ..Default::default() };
    match mt_core::engine::image::compress::compress_to_target(
        &png,
        SizeTarget::Range { min: 20_000, max: 50_000 },
        Bias::Balanced,
        opts,
    ) {
        Ok(outcome) => match outcome.solved() {
            Some(s) => format!(
                "engine ok: {} bytes {} the 20-50 KB window, {}, {} probes, {} ms",
                s.size,
                if s.size >= 20_000 && s.size <= 50_000 { "inside" } else { "OUTSIDE" },
                s.knob,
                s.probes,
                started.elapsed().as_millis()
            ),
            None => format!("engine reported no solution: {outcome:?}"),
        },
        Err(e) => format!("FAILED in the solver: {e}"),
    }
}

/// What the shell resolved at startup.
///
/// Worth a command of its own because on a phone there is no console to ask,
/// and "it just closed" is the usual bug report.
#[tauri::command]
async fn boot_report(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let store = state.store.lock().map_err(|_| "history was busy".to_string())?;
    Ok(serde_json::json!({
        "output": state.output_dir.display().to_string(),
        "models": state.model_dir.display().to_string(),
        "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "workers": rayon::current_num_threads(),
        "files": store.all_files().map(|f| f.len()).unwrap_or(0),
    }))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let workers = cap_worker_threads();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            // Internal storage, and not a preference: `mt-store` runs SQLite
            // in WAL mode, which needs real mmap and file locking. Neither
            // survives on the FUSE-backed external paths or through SAF.
            let data_dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let store = Store::open(&data_dir)?;

            // There is no Pictures\Kitbox to write to under scoped storage.
            // Finished files land here first and are published to MediaStore
            // after, which is how they reach Photos and Files without this
            // app holding a storage permission at all.
            let output_dir = data_dir.join("output");
            std::fs::create_dir_all(&output_dir)?;

            let model_dir = data_dir.join("models");
            let preset_dir = data_dir.join("presets");
            if let Err(e) = presets::prepare(&preset_dir) {
                eprintln!("presets: the folder could not be prepared: {e}");
            }

            // Where `Incoming.kt` puts what another app shared. Both
            // sides name the cache directory rather than passing a path
            // across, and the boot line below prints it so a mismatch shows
            // up at once rather than as a share that silently never arrives.
            let cache_dir = app.path().app_cache_dir()?;
            std::fs::create_dir_all(&cache_dir)?;
            let incoming = cache_dir.join("incoming.json");
            let opening = cache_dir.join("opening");

            // Pieces of a file that was being handed over when the app was
            // last killed. They are bytes of somebody's document in a cache
            // that nothing will come back for, so they go at startup rather
            // than waiting for Android to decide it needs the room.
            let staging = cache_dir.join("staging");
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging)?;
            let _ = STAGE_DIR.set(staging);

            app.manage(AppState {
                store: Mutex::new(store),
                output_dir,
                model_dir,
                preset_dir: preset_dir.clone(),
                incoming,
                opening,
            });

            // The retention rule, if there is one. Before anything else can
            // add to history, so a run is never racing a job.
            let policy = retention::load(&preset_dir);
            if policy.enabled {
                // Two bindings rather than one: `app.state()` hands back a
                // guard, and matching on a lock taken straight out of a
                // temporary drops it before the match arms have finished
                // borrowing from it.
                let state = app.state::<AppState>();
                let locked = state.store.lock();
                match locked {
                    Ok(store) => match retention::run(&store, &policy, now_ms()) {
                        Ok(swept) if swept.forgotten > 0 => println!(
                            "retention: forgot {} old {}, freeing {}",
                            swept.forgotten,
                            if swept.forgotten == 1 { "copy" } else { "copies" },
                            format_size(swept.freed)
                        ),
                        Ok(_) => {}
                        Err(e) => eprintln!("retention: {e}"),
                    },
                    Err(_) => eprintln!("retention: history was busy at start"),
                }
            }

            println!("kitbox: data at {}", data_dir.display());
            println!("kitbox: shares arrive in {}", cache_dir.display());
            println!("kitbox: {workers} worker threads");
            println!("kitbox: {}", engine_self_check());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            compress_file,
            inspect_pdf,
            pdf_pages,
            pdf_previews,
            apply_pages,
            split_pdf,
            merge_pdfs,
            images_to_pdf,
            pdf_to_images,
            transform_image,
            watermark_pdf,
            number_pages,
            crop_pdf,
            watermark_image,
            repair_pdf,
            pdf_to_markdown,
            scan_preview,
            scan_to_pdf,
            signature_preview,
            save_signature,
            sign_pdf,
            redact_pdf,
            form_fields,
            fill_form,
            annotate_pdf,
            models_ready,
            fetch_models,
            network_cost,
            html_to_pdf,
            html_to_image,
            take_opening,
            stage_begin,
            stage_chunk,
            stage_abort,
            ocr_pdf,
            remove_background,
            upscale_image,
            blur_faces,
            adjust_image,
            pdf_to_archive,
            make_meme,
            rerun_recipe,
            forget_entry,
            set_pinned,
            entry_story,
            retention,
            retention_preview,
            set_retention,
            run_retention,
            recipes,
            save_recipe,
            delete_recipe,
            run_recipe,
            take_shell_run,
            share_output,
            tidy_history,
            count_missing,
            list_presets,
            save_preset,
            delete_preset,
            check_preset,
            fix_preset,
            batch_start,
            batch_item,
            batch_finish,
            cancel_batch,
            upscale_estimate,
            compare_pdfs,
            pdf_security,
            protect_pdf,
            unlock_pdf,
            recent_history,
            history_thumbnail,
            storage_usage,
            output_folder,
            boot_report,
        ])
        .run(tauri::generate_context!())
        .expect("Kitbox could not start");
}

#[cfg(test)]
mod font_tests {
    use super::{caption_font, BUNDLED_DISPLAY_FONT};

    fn flat_png(w: u32, h: u32) -> Vec<u8> {
        let mut rgb = image::RgbImage::new(w, h);
        for p in rgb.pixels_mut() {
            *p = image::Rgb([128, 128, 128]);
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(rgb)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// Not "the bytes are 32 KB and start with the right magic number", which
    /// a truncated or wrongly unwrapped file would also pass. Draw with it.
    ///
    /// The whole reason this face is in the binary is that a caption came out
    /// thin, and before that the worry was that it might come out blank. A
    /// font the rasteriser cannot read produces a picture with nothing on it
    /// and no error at all, so the test counts what landed on the picture.
    #[test]
    fn the_bundled_face_actually_draws() {
        let picture = flat_png(800, 600);
        let options = mt_core::engine::image::MemeOptions {
            top: "TOP".into(),
            bottom: "BOTTOM".into(),
            ..Default::default()
        };
        let (image, _) = mt_core::engine::image::meme(&picture, BUNDLED_DISPLAY_FONT, &options)
            .expect("the bundled face is readable");

        let rgb = image.to_rgb8();
        let ink = rgb.pixels().filter(|p| p.0.iter().any(|&c| c.abs_diff(128) > 10)).count();
        assert!(
            ink > 2_000,
            "only {ink} pixels differ from the background — the captions did not draw"
        );
    }

    /// Captions do not consult the phone, so this holds on every device and
    /// in CI, where `/system/fonts` does not exist at all.
    #[test]
    fn captions_never_depend_on_what_the_phone_has() {
        assert_eq!(caption_font().unwrap(), BUNDLED_DISPLAY_FONT);
    }

    /// The OFL lets Kitbox ship this face as long as the licence ships with
    /// it. Deleting the file would be a licence breach that nothing else in
    /// the build would notice.
    #[test]
    fn the_bundled_face_keeps_its_licence() {
        let licence =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts/LICENSE-SpaceGrotesk.txt");
        let text = std::fs::read_to_string(&licence)
            .unwrap_or_else(|e| panic!("{}: {e}", licence.display()));
        assert!(text.contains("SIL Open Font License"), "wrong licence text");
        assert!(text.contains("Space Grotesk"), "licence names another font");
    }
}

#[cfg(test)]
mod icc_tests {
    use super::srgb_v2_profile;

    /// The parts of an ICC profile a reader looks at before anything else.
    ///
    /// These bytes were checked once against littlecms, which parsed the
    /// profile, called it a v2.1 matrix/TRC display profile, and converted
    /// with it: mid grey came out at L* 53.7 and pure red at L* 54, a* 81,
    /// b* 70, which are sRGB's published values and could not come out right
    /// if the primaries or the curve were wrong. This test cannot repeat
    /// that - there is no ICC parser in the tree - so it guards the structure
    /// instead, which is what a hand-assembled profile is likely to break.
    #[test]
    fn the_profile_is_shaped_like_a_profile() {
        let p = srgb_v2_profile();

        assert_eq!(
            u32::from_be_bytes(p[0..4].try_into().unwrap()) as usize,
            p.len(),
            "the size in the header must be the real size"
        );
        assert_eq!(&p[36..40], b"acsp", "the signature that says this is a profile");
        assert_eq!(&p[8..12], &[0x02, 0x10, 0x00, 0x00], "version 2.1, for PDF/A-1b");
        assert_eq!(&p[12..16], b"mntr");
        assert_eq!(&p[16..20], b"RGB ");
        assert_eq!(&p[20..24], b"XYZ ");

        let count = u32::from_be_bytes(p[128..132].try_into().unwrap()) as usize;
        assert_eq!(count, 9, "desc, wtpt, three primaries, three curves, cprt");

        let mut seen = Vec::new();
        for i in 0..count {
            let at = 132 + i * 12;
            let sig = &p[at..at + 4];
            let offset = u32::from_be_bytes(p[at + 4..at + 8].try_into().unwrap()) as usize;
            let size = u32::from_be_bytes(p[at + 8..at + 12].try_into().unwrap()) as usize;
            assert!(offset % 4 == 0, "every tag starts on a four-byte boundary");
            assert!(offset + size <= p.len(), "a tag points past the end");
            seen.push((sig.to_vec(), offset));
        }

        let tags: Vec<&[u8]> = seen.iter().map(|(s, _)| s.as_slice()).collect();
        for wanted in
            [&b"desc"[..], b"wtpt", b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC", b"cprt"]
        {
            assert!(tags.contains(&wanted), "missing {}", String::from_utf8_lossy(wanted));
        }

        // The three curves are one run of bytes pointed at three times. If
        // that ever stops being true the profile still works, but it grows by
        // four kilobytes, so it is worth noticing.
        let curve_offsets: Vec<usize> =
            seen.iter().filter(|(sig, _)| sig.ends_with(b"TRC")).map(|(_, at)| *at).collect();
        assert_eq!(curve_offsets[0], curve_offsets[1]);
        assert_eq!(curve_offsets[1], curve_offsets[2]);

        // The curve itself: 1024 points, running the whole range.
        let at = curve_offsets[0];
        assert_eq!(&p[at..at + 4], b"curv");
        let points = u32::from_be_bytes(p[at + 8..at + 12].try_into().unwrap()) as usize;
        assert_eq!(points, 1024);
        let first = u16::from_be_bytes(p[at + 12..at + 14].try_into().unwrap());
        let last_at = at + 12 + (points - 1) * 2;
        let last = u16::from_be_bytes(p[last_at..last_at + 2].try_into().unwrap());
        assert_eq!(first, 0, "black stays black");
        assert_eq!(last, 65535, "white stays white");
    }

    /// Two builds of the same binary should produce the same bytes, which is
    /// why the creation date in the header is left empty rather than filled
    /// in with the time the profile happened to be built.
    #[test]
    fn the_profile_does_not_change_between_calls() {
        assert_eq!(srgb_v2_profile(), srgb_v2_profile());
        assert_eq!(&srgb_v2_profile()[24..36], &[0u8; 12]);
    }
}
