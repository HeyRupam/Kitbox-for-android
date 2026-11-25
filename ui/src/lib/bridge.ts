/**
 * The one place the UI talks to the outside world.
 *
 * On the desktop the work goes to the Rust core over Tauri commands. In a plain
 * browser it falls back to the canvas engine and a localStorage history, so
 * every screen can be developed and demonstrated without a build of the shell.
 * Screens never check which mode they're in — they call these functions.
 */

import { compressInBrowser } from "./browserEngine";
import type {
  HtmlSource,
  HtmlResult,
  HtmlPageSetup,
  HtmlShotSetup,
  HtmlShotResult,
  CompressRequest,
  CompressResult,
  ExportedPageResult,
  HistoryEntry,
  ImagesToPdfOptions,
  PageInfo,
  PageOp,
  PageOpResult,
  PdfReport,
  Protection,
  SecurityInfo,
  SecurityResult,
  SplitMode,
  SplitPartResult,
  StorageUsage,
  TransformOp,
  TransformOptions,
  TransformResult,
  CompareResult,
  CropResult,
  ImageMark,
  ImageWatermarkOptions,
  CropSpec,
  MarkdownOptions,
  MarkdownResult,
  NumberResult,
  AnnotateResult,
  AdjustOptions,
  BatchOp,
  BatchStep,
  LoadedPresets,
  Policy,
  Preset,
  PresetFixResult,
  PresetReport,
  RerunResult,
  ShellRun,
  Swept,
  SweptByAge,
  Chain,
  Story,
  RecipeRun,
  BatchResult,
  ArchivePart,
  MemeOptions,
  MemeResult,
  ArchiveResult,
  AdjustResult,
  BlurOptions,
  CutoutOptions,
  FacesResult,
  UpscaleOptions,
  UpscaleResult,
  CutoutResult,
  ModelStatus,
  OcrOptions,
  OcrResult,
  Annotation,
  FillOptions,
  FillResult,
  FormField,
  RedactOptions,
  RedactResult,
  RepairResult,
  SignatureOptions,
  SignaturePreview,
  SignOptions,
  SignResult,
  ScanOptions,
  ScanPreview,
  ScanResult,
  PageNumberOptions,
  WatermarkOptions,
  WatermarkResult,
} from "./types";

/**
 * File bytes, as they go to the engine.
 *
 * Not Array.from: serde takes a JSON array of numbers happily, but measured on
 * a phone a 12 MP photo is 6.15 MB and becomes 22.1 MB of decimal text, held
 * three times over at once - as this number array, as the JSON, and as the Vec
 * at the far end. Base64 is 8.2 MB and encodes four times faster.
 *
 * Chunked through String.fromCharCode because spreading a six-million element
 * array into a call blows the argument limit, which shows up as a RangeError
 * on exactly the large files this exists for.
 */
function wire(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk) as unknown as number[]);
  }
  return btoa(binary);
}

/** Beyond this, a file is sliced rather than sent in one message. */
const INLINE_MAX = 4 * 1000 * 1000;

/** How much goes in each slice. */
const CHUNK = 4 * 1000 * 1000;

/**
 * The most pixels to send, which is the engine's ceiling too.
 *
 * A decoded picture is four bytes a pixel whatever it weighed on disk: a
 * 108 megapixel photograph is about 12 MB of JPEG and 432 MB once anything
 * opens it. Rust refuses past this because it must; here it is avoided
 * instead, by sending a smaller picture and saying so.
 */
const MOST_PIXELS = 24_000_000;

/**
 * A file, in a form the engine can be handed.
 *
 * Either base64 as before, or - past [INLINE_MAX] - the name of a handover
 * that has already happened a slice at a time. Rust tells them apart, so
 * every command takes either without knowing which it got.
 *
 * Slicing is not about speed. A webview holding the whole file, the whole
 * base64 of it and the message besides is three copies of something already
 * large, on a device that kills an app for asking; this way the most that
 * exists at once is one slice.
 */
export async function handOver(file: File): Promise<string> {
  const ready = await withinReach(file);

  if (ready.size <= INLINE_MAX) {
    return wire(new Uint8Array(await ready.arrayBuffer()));
  }

  const token = await invoke<string>("stage_begin", {});
  try {
    for (let at = 0; at < ready.size; at += CHUNK) {
      const slice = new Uint8Array(await ready.slice(at, at + CHUNK).arrayBuffer());
      await invoke<number>("stage_chunk", { token, chunk: wire(slice) });
    }
  } catch (e) {
    // Leaving the pieces behind would be somebody's document sitting in a
    // cache that nothing will come back for.
    await invoke("stage_abort", { token }).catch(() => undefined);
    throw e;
  }
  return `staged:${token}`;
}

/**
 * The same picture, small enough to open, if it was not already.
 *
 * Anything that is not a picture, and any picture whose size cannot be read
 * from its header, is passed along untouched - Rust has the same ceiling and
 * will say so rather than fall over.
 *
 * The resize happens inside `createImageBitmap`, which is the point: given a
 * target size it decodes at that size, so the full picture never exists.
 * Reading the dimensions first is what makes that possible, and is why the
 * header is parsed by hand rather than decoded for.
 */
async function withinReach(file: File): Promise<Blob> {
  const size = await headerSize(file);
  if (!size || size.width * size.height <= MOST_PIXELS) return file;

  const scale = Math.sqrt(MOST_PIXELS / (size.width * size.height));
  const width = Math.max(1, Math.floor(size.width * scale));
  const height = Math.max(1, Math.floor(size.height * scale));

  try {
    const bitmap = await createImageBitmap(file, {
      resizeWidth: width,
      resizeHeight: height,
      resizeQuality: "high",
    });
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    const ctx = canvas.getContext("2d");
    if (!ctx) return file;
    ctx.drawImage(bitmap, 0, 0);
    bitmap.close();

    const type = file.type === "image/png" ? "image/png" : "image/jpeg";
    const blob = await new Promise<Blob | null>((done) => canvas.toBlob(done, type, 0.92));
    canvas.width = 0;
    canvas.height = 0;
    if (!blob) return file;

    announce(
      `That photo is ${mp(size.width * size.height)} megapixels, more than this phone can ` +
        `open at once, so Kitbox is working from a ${width} x ${height} copy of it.`,
    );
    return blob;
  } catch {
    // Out of memory, or a format the decoder would not resize. Rust still
    // has the ceiling, and refusing there says more than guessing here.
    return file;
  }
}

const mp = (pixels: number) => (pixels / 1_000_000).toFixed(0);

/**
 * A picture's size, read from the first few kilobytes rather than decoded.
 *
 * PNG and JPEG only, which between them is every photograph a phone takes
 * and nearly every screenshot. Anything else returns nothing and is left
 * alone: guessing at a format is how a file that was fine gets mangled.
 */
async function headerSize(file: File): Promise<{ width: number; height: number } | null> {
  if (!file.type.startsWith("image/")) return null;
  const head = new DataView(await file.slice(0, 256 * 1024).arrayBuffer());
  if (head.byteLength < 24) return null;

  // PNG: an IHDR chunk, always first, always at the same offset.
  if (head.getUint32(0) === 0x89504e47) {
    return { width: head.getUint32(16), height: head.getUint32(20) };
  }

  // JPEG: walk the markers to the frame header, which carries the size.
  if (head.getUint16(0) === 0xffd8) {
    let at = 2;
    while (at + 9 < head.byteLength) {
      if (head.getUint8(at) !== 0xff) {
        at++;
        continue;
      }
      const marker = head.getUint8(at + 1);
      // Every SOF except the four that are not frame headers at all.
      if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) {
        return { height: head.getUint16(at + 5), width: head.getUint16(at + 7) };
      }
      if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
        at += 2;
        continue;
      }
      at += 2 + head.getUint16(at + 2);
    }
  }
  return null;
}

/**
 * Something the person should know, said once, in passing.
 *
 * An event rather than a return value because this happens inside a call
 * that forty screens make and none of them has a place to put a sentence.
 * `App` listens and shows it.
 */
function announce(note: string) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent("kitbox-note", { detail: note }));
}

export function isDesktop(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

async function invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const core = await import("@tauri-apps/api/core");
  return core.invoke<T>(command, args);
}

export function isPdf(file: File): boolean {
  return file.type === "application/pdf" || file.name.toLowerCase().endsWith(".pdf");
}

export async function compress(file: File, req: Omit<CompressRequest, "bytes" | "path">) {
  if (!isDesktop()) {
    if (isPdf(file)) {
      // The canvas fallback can decode images, not documents. Say so plainly
      // rather than failing somewhere deeper.
      throw new Error(
        "PDF compression runs in the Rust engine, which the browser preview doesn't have. Open the desktop app to compress PDFs.",
      );
    }
    const result = await compressInBrowser(file, req);
    rememberLocally(result);
    return result;
  }
  const bytes = await handOver(file);
  return invoke<CompressResult>("compress_file", {
    request: { ...req, bytes: bytes, name: file.name },
  });
}

/** Read a PDF's byte breakdown without changing it. */
export async function inspectPdf(file: File): Promise<PdfReport | null> {
  if (!isDesktop()) return null;
  const bytes = await handOver(file);
  return invoke<PdfReport>("inspect_pdf", { bytes: bytes });
}

/**
 * Hand a finished file to another app.
 *
 * The Windows button opened Explorer at Pictures\Kitbox. There is no such
 * folder here: results are written into the app's own storage, which no file
 * manager will show. The share sheet is not a consolation for that - it is
 * what people wanted the folder for. The photo was always on its way to a
 * form, a chat or a mail, and this puts it there in one step instead of
 * three.
 */
export async function shareOutput(path: string): Promise<void> {
  if (!isDesktop()) requireDesktop("Sharing a file");
  await invoke("share_output", { path });
}

export async function outputFolder(): Promise<string | null> {
  if (!isDesktop()) return null;
  return invoke<string>("output_folder");
}

export async function recentHistory(limit = 24): Promise<HistoryEntry[]> {
  if (!isDesktop()) return readLocalHistory().slice(0, limit);
  return invoke<HistoryEntry[]>("recent_history", { limit });
}

/**
 * The picture for a history entry, as a data URL.
 *
 * Fetched one at a time and cached, so opening the gallery doesn't pull every
 * thumbnail at once.
 */
const thumbCache = new Map<string, string | null>();

export async function historyThumbnail(hash: string): Promise<string | null> {
  if (!isDesktop()) return null;
  const cached = thumbCache.get(hash);
  if (cached !== undefined) return cached;
  try {
    const url = await invoke<string | null>("history_thumbnail", { hash });
    thumbCache.set(hash, url);
    return url;
  } catch {
    thumbCache.set(hash, null);
    return null;
  }
}

export async function storageUsage(): Promise<StorageUsage> {
  if (!isDesktop()) {
    const rows = readLocalHistory();
    return { files: rows.length, bytes: rows.reduce((n, r) => n + r.size, 0), jobs: rows.length };
  }
  return invoke<StorageUsage>("storage_usage");
}

/* ---- browser-mode history ---- */

const LOCAL_KEY = "kitbox.history.v1";

function readLocalHistory(): HistoryEntry[] {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return raw ? (JSON.parse(raw) as HistoryEntry[]) : [];
  } catch {
    return [];
  }
}

function rememberLocally(result: CompressResult) {
  if (result.status === "infeasible") return;
  try {
    const rows = readLocalHistory();
    rows.unshift({
      hash: `${Date.now()}`,
      name: result.name,
      kind: "jpeg",
      size: result.size,
      createdAt: Date.now(),
      summary: `${formatSize(result.originalSize)} → ${formatSize(result.size)}, ${result.knob}`,
      pinned: false,
    });
    localStorage.setItem(LOCAL_KEY, JSON.stringify(rows.slice(0, 200)));
  } catch {
    // A full or disabled localStorage must not break compression.
  }
}

export function formatSize(bytes: number): string {
  if (bytes >= 1_000_000_000) return `${(bytes / 1_000_000_000).toFixed(2)} GB`;
  if (bytes >= 1_000_000) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  if (bytes >= 1_000) return `${Math.round(bytes / 1_000)} KB`;
  return `${bytes} B`;
}

export function describeScore(score: number): string {
  const pct = Math.min(100, Math.max(0, score * 100));
  const verdict =
    score >= 0.98
      ? "near identical"
      : score >= 0.95
        ? "very close"
        : score >= 0.9
          ? "slightly softer"
          : score >= 0.8
            ? "visibly compressed"
            : "heavily compressed";
  return `${pct.toFixed(1)}% visually identical — ${verdict}`;
}

/* ---- page tools (desktop only) ---- */

function requireDesktop(what: string): never {
  throw new Error(
    `${what} runs in the Rust engine, which the browser preview doesn't have. Open the desktop app.`,
  );
}

export async function pdfPages(file: File): Promise<PageInfo[]> {
  if (!isDesktop()) requireDesktop("Page tools");
  const bytes = await handOver(file);
  return invoke<PageInfo[]>("pdf_pages", { bytes: bytes });
}

/** Thumbnails as data URLs; null where the page isn't a single image. */
export async function pdfPreviews(file: File, maxPx = 180): Promise<(string | null)[]> {
  if (!isDesktop()) return [];
  const bytes = await handOver(file);
  return invoke<(string | null)[]>("pdf_previews", { bytes: bytes, maxPx });
}

export async function applyPages(file: File, ops: PageOp[]): Promise<PageOpResult> {
  if (!isDesktop()) requireDesktop("Page tools");
  const bytes = await handOver(file);
  return invoke<PageOpResult>("apply_pages", {
    request: { bytes: bytes, name: file.name, ops },
  });
}

export async function splitPdf(file: File, mode: SplitMode): Promise<SplitPartResult[]> {
  if (!isDesktop()) requireDesktop("Split");
  const bytes = await handOver(file);
  return invoke<SplitPartResult[]>("split_pdf", {
    request: { bytes: bytes, name: file.name, mode },
  });
}

export async function mergePdfs(files: File[], name: string): Promise<PageOpResult> {
  if (!isDesktop()) requireDesktop("Merge");
  const payload = await Promise.all(
    files.map(async (f) => ({ bytes: await handOver(f) })),
  );
  return invoke<PageOpResult>("merge_pdfs", { request: { files: payload, name } });
}

export async function imagesToPdf(
  files: File[],
  name: string,
  options: ImagesToPdfOptions,
): Promise<PageOpResult> {
  if (!isDesktop()) requireDesktop("Building a PDF");
  const images = await Promise.all(
    files.map(async (f) => ({ bytes: await handOver(f) })),
  );
  return invoke<PageOpResult>("images_to_pdf", { request: { images, name, options } });
}

export async function scanPreview(
  file: File,
  options: ScanOptions,
  maxPx = 900,
): Promise<ScanPreview> {
  if (!isDesktop()) requireDesktop("Scanning a photograph");
  const bytes = await handOver(file);
  return invoke<ScanPreview>("scan_preview", { bytes: bytes, options, maxPx });
}

export async function scanToPdf(
  files: File[],
  name: string,
  options: ScanOptions,
  pdf: ImagesToPdfOptions,
): Promise<ScanResult> {
  if (!isDesktop()) requireDesktop("Scanning to PDF");
  const images = await Promise.all(
    files.map(async (f) => ({ bytes: await handOver(f) })),
  );
  return invoke<ScanResult>("scan_to_pdf", { request: { images, name, options, pdf } });
}

export async function signaturePreview(
  file: File,
  options: SignatureOptions,
): Promise<SignaturePreview> {
  if (!isDesktop()) requireDesktop("Cutting out a signature");
  const bytes = await handOver(file);
  return invoke<SignaturePreview>("signature_preview", { bytes: bytes, options });
}

export async function saveSignature(
  file: File,
  name: string,
  options: SignatureOptions,
): Promise<TransformResult> {
  if (!isDesktop()) requireDesktop("Saving a signature");
  const bytes = await handOver(file);
  return invoke<TransformResult>("save_signature", {
    request: { bytes: bytes, name, options },
  });
}

export async function signPdf(
  file: File,
  signaturePng: Uint8Array,
  options: SignOptions,
): Promise<SignResult> {
  if (!isDesktop()) requireDesktop("Signing a PDF");
  const bytes = await handOver(file);
  return invoke<SignResult>("sign_pdf", {
    request: {
      bytes: bytes,
      name: file.name,
      signature: wire(signaturePng),
      options,
    },
  });
}

/** Pull the bytes back out of a `data:` URL, for handing a preview to a tool. */
export function bytesFromDataUrl(url: string): Uint8Array {
  const binary = atob(url.slice(url.indexOf(",") + 1));
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

export async function redactPdf(file: File, options: RedactOptions): Promise<RedactResult> {
  if (!isDesktop()) requireDesktop("Redacting");
  const bytes = await handOver(file);
  return invoke<RedactResult>("redact_pdf", {
    request: { bytes: bytes, name: file.name, options },
  });
}

export async function formFields(file: File): Promise<FormField[]> {
  if (!isDesktop()) requireDesktop("Reading a form");
  const bytes = await handOver(file);
  return invoke<FormField[]>("form_fields", { bytes: bytes });
}

export async function fillForm(file: File, options: FillOptions): Promise<FillResult> {
  if (!isDesktop()) requireDesktop("Filling a form");
  const bytes = await handOver(file);
  return invoke<FillResult>("fill_form", {
    request: { bytes: bytes, name: file.name, options },
  });
}

export async function annotatePdf(
  file: File,
  marks: Annotation[],
): Promise<AnnotateResult> {
  if (!isDesktop()) requireDesktop("Drawing on a page");
  const bytes = await handOver(file);
  return invoke<AnnotateResult>("annotate_pdf", {
    request: { bytes: bytes, name: file.name, options: { marks } },
  });
}

/** Which tools need a download, by the name the registry knows them by. */
export type ModelSet = "ocr" | "cutout" | "upscale" | "faces";

export async function modelsReady(set: ModelSet): Promise<ModelStatus> {
  if (!isDesktop()) requireDesktop("Checking for models");
  return invoke<ModelStatus>("models_ready", { set });
}

export async function fetchModels(set: ModelSet): Promise<ModelStatus> {
  if (!isDesktop()) requireDesktop("Downloading models");
  return invoke<ModelStatus>("fetch_models", { set });
}

export async function htmlToPdf(
  source: HtmlSource,
  name: string,
  setup: HtmlPageSetup,
): Promise<HtmlResult> {
  return invoke<HtmlResult>("html_to_pdf", { request: { source, name, setup } });
}

export async function htmlToImage(
  source: HtmlSource,
  name: string,
  setup: HtmlShotSetup,
): Promise<HtmlShotResult> {
  return invoke<HtmlShotResult>("html_to_image", { request: { source, name, setup } });
}

/**
 * What using the connection would cost: "unmetered", "metered", "offline",
 * or "unknown" when the platform will not say.
 *
 * Reported, never enforced. It is somebody's own connection and their own
 * decision; the only thing worth fixing is that they were not told which
 * kind it was until after seventy megabytes had gone.
 */
export async function networkCost(): Promise<string> {
  if (!isDesktop()) return "unknown";
  try {
    return await invoke<string>("network_cost", {});
  } catch {
    return "unknown";
  }
}

export async function removeBackground(
  file: File,
  options: CutoutOptions,
  preview: boolean,
): Promise<CutoutResult> {
  if (!isDesktop()) requireDesktop("Removing a background");
  const bytes = await handOver(file);
  return invoke<CutoutResult>("remove_background", {
    request: { bytes: bytes, name: file.name, options, preview },
  });
}

export async function ocrPdf(
  file: File,
  options: OcrOptions,
  searchable: boolean,
): Promise<OcrResult> {
  if (!isDesktop()) requireDesktop("Reading a scan");
  const bytes = await handOver(file);
  return invoke<OcrResult>("ocr_pdf", {
    request: { bytes: bytes, name: file.name, options, searchable },
  });
}

export async function upscaleImage(
  file: File,
  options: UpscaleOptions,
): Promise<UpscaleResult> {
  if (!isDesktop()) requireDesktop("Upscaling");
  const bytes = await handOver(file);
  return invoke<UpscaleResult>("upscale_image", {
    request: { bytes: bytes, name: file.name, options },
  });
}

/** Roughly how long reconstructing this many pixels will take, in seconds. */
export async function upscaleEstimate(width: number, height: number): Promise<number> {
  if (!isDesktop()) return 0;
  return invoke<number>("upscale_estimate", { width, height });
}

export async function blurFaces(
  file: File,
  options: BlurOptions,
  preview: boolean,
): Promise<FacesResult> {
  if (!isDesktop()) requireDesktop("Covering faces");
  const bytes = await handOver(file);
  return invoke<FacesResult>("blur_faces", {
    request: { bytes: bytes, name: file.name, options, preview },
  });
}

export async function adjustImage(
  file: File,
  options: AdjustOptions,
  preview: boolean,
  maxPx = 1100,
): Promise<AdjustResult> {
  if (!isDesktop()) requireDesktop("Adjusting a photo");
  const bytes = await handOver(file);
  return invoke<AdjustResult>("adjust_image", {
    request: { bytes: bytes, name: file.name, options, preview, maxPx },
  });
}

export async function pdfToArchive(
  file: File,
  part: ArchivePart,
  checkOnly: boolean,
  title?: string,
  author?: string,
): Promise<ArchiveResult> {
  if (!isDesktop()) requireDesktop("Preparing for archiving");
  const bytes = await handOver(file);
  return invoke<ArchiveResult>("pdf_to_archive", {
    request: {
      bytes: bytes,
      name: file.name,
      part,
      title: title || null,
      author: author || null,
      checkOnly,
    },
  });
}

export async function makeMeme(
  file: File,
  options: MemeOptions,
  preview: boolean,
): Promise<MemeResult> {
  if (!isDesktop()) requireDesktop("Captioning a picture");
  const bytes = await handOver(file);
  return invoke<MemeResult>("make_meme", {
    request: { bytes: bytes, name: file.name, options, preview },
  });
}

/**
 * Run `op` over every file, one call per file.
 *
 * Sending the whole pile in one message would be the obvious shape and the
 * wrong one: bytes cross this boundary as JSON, where a 4 MB photo measures
 * about 14 MB, so forty of them would be half a gigabyte in a single string.
 * A file at a time keeps the peak at one file and lets the screen fill in as
 * it goes, which is also why `onStep` reports a finished file rather than a
 * fraction.
 */
/**
 * Do a past job again, on a file you choose now.
 *
 * Only the entry's hash goes across — the settings are read from history on
 * the other side, so what runs is what was recorded rather than something this
 * screen pieced back together.
 */
export async function rerunRecipe(hash: string, file: File): Promise<RerunResult> {
  if (!isDesktop()) requireDesktop("Running a past job again");
  const bytes = await handOver(file);
  return invoke<RerunResult>("rerun_recipe", {
    request: { hash, name: file.name, bytes },
  });
}

/**
 * Forget one entry: its row, its job and Kitbox's own copy of the bytes.
 *
 * The finished file in your output folder is yours and stays where it is.
 */
export async function forgetEntry(hash: string): Promise<StorageUsage> {
  if (!isDesktop()) requireDesktop("Forgetting an entry");
  return invoke<StorageUsage>("forget_entry", { hash });
}

/** Entries pointing at a file that is no longer there. */
export async function countMissing(): Promise<number> {
  if (!isDesktop()) return 0;
  return invoke<number>("count_missing", {});
}

/** Forget every entry whose file has gone. Pinned ones are left alone. */
export async function tidyHistory(): Promise<Swept> {
  if (!isDesktop()) requireDesktop("Tidying history");
  return invoke<Swept>("tidy_history", {});
}

/** Keep an entry whatever else is tidied away. */
export async function setPinned(hash: string, pinned: boolean): Promise<boolean> {
  if (!isDesktop()) requireDesktop("Pinning");
  return invoke<boolean>("set_pinned", { hash, pinned });
}

/** The chain that produced a file, and anything made from it since. */
export async function entryStory(hash: string): Promise<Story> {
  if (!isDesktop()) requireDesktop("Looking at a file's history");
  return invoke<Story>("entry_story", { hash });
}

/* ---------- recipes ---------- */

export async function recipes(): Promise<Chain[]> {
  if (!isDesktop()) requireDesktop("Recipes");
  return invoke<Chain[]>("recipes", {});
}

export async function saveRecipe(chain: Chain): Promise<Chain[]> {
  if (!isDesktop()) requireDesktop("Recipes");
  return invoke<Chain[]>("save_recipe", { chain });
}

export async function deleteRecipe(id: string): Promise<Chain[]> {
  if (!isDesktop()) requireDesktop("Recipes");
  return invoke<Chain[]>("delete_recipe", { id });
}

/** Run every step of a recipe over the files, in order. */
export async function runRecipe(chain: Chain, files: File[]): Promise<RecipeRun> {
  if (!isDesktop()) requireDesktop("Recipes");
  const payload = await Promise.all(
    files.map(async (f) => ({
      name: f.name,
      bytes: await handOver(f),
    })),
  );
  return invoke<RecipeRun>("run_recipe", { request: { chain, files: payload } });
}

/* ---------- letting history forget by itself ---------- */

export async function retention(): Promise<Policy> {
  if (!isDesktop()) requireDesktop("Retention");
  return invoke<Policy>("retention", {});
}

export async function setRetention(policy: Policy): Promise<Policy> {
  if (!isDesktop()) requireDesktop("Retention");
  return invoke<Policy>("set_retention", { policy });
}

/** What the rule would take right now — answered even when it is off. */
export async function retentionPreview(policy: Policy): Promise<SweptByAge> {
  if (!isDesktop()) requireDesktop("Retention");
  return invoke<SweptByAge>("retention_preview", { policy });
}

/** Apply it now rather than at the next start. */
export async function runRetention(policy: Policy): Promise<SweptByAge> {
  if (!isDesktop()) requireDesktop("Retention");
  return invoke<SweptByAge>("run_retention", { policy });
}

/* ---------- watched folders ---------- */

/**
 * Ask for a file on disk, by path.
 *
 * The browser's file input hands over bytes and a name, never a location —
 * which is no use to the renderer, because it has to load the page itself to
 * follow the stylesheets and pictures sitting beside it.
 */
export async function pickFile(
  what: string,
  extensions: string[],
): Promise<string | null> {
  if (!isDesktop()) requireDesktop("Choosing a file");
  const { open } = await import("@tauri-apps/plugin-dialog");
  const chosen = await open({
    multiple: false,
    filters: [{ name: what, extensions }],
  });
  return typeof chosen === "string" ? chosen : null;
}

/** Ask for a folder. Returns null if the dialog was dismissed. */
export async function pickFolder(): Promise<string | null> {
  if (!isDesktop()) requireDesktop("Choosing a folder");
  const { open } = await import("@tauri-apps/plugin-dialog");
  const chosen = await open({ directory: true, multiple: false });
  return typeof chosen === "string" ? chosen : null;
}

/* ---------- the clipboard key ---------- */

/* ---------- the Windows right-click menu ---------- */

/**
 * Whatever a right-click left for the screen, if anything.
 *
 * A launch from Explorer starts the app and finishes the work before the
 * screen has mounted, so the event alone would be missed exactly when the app
 * was opened by the menu. This picks up what was left.
 */
export async function takeShellRun(): Promise<ShellRun | null> {
  if (!isDesktop()) return null;
  return invoke<ShellRun | null>("take_shell_run", {});
}

/**
 * Which tool a launcher shortcut or the Quick Settings tile asked for.
 *
 * Taken once, like a share, and empty the rest of the time. The id is not to
 * be trusted: the activity is exported, so check it against the tiles before
 * opening anything.
 */
export async function takeOpening(): Promise<string | null> {
  if (!isDesktop()) return null;
  return invoke<string | null>("take_opening", {});
}

/** Called again while the app is already open and a right-click arrives. */
export async function onShellRun(handle: (run: ShellRun) => void): Promise<() => void> {
  if (!isDesktop()) return () => undefined;
  const { listen } = await import("@tauri-apps/api/event");
  return listen<ShellRun>("shell-run", (event) => handle(event.payload));
}

/** Rebuild the files another app shared, or a right-click handed over. */
export function filesFromShell(run: ShellRun): File[] {
  return run.files.map((f) => new File([unwire(f.bytes)], f.name, { type: guessType(f.name) }));
}

/**
 * The other end of `wire`: base64 back to bytes.
 *
 * An array is still accepted, mirroring what the Rust side tolerates on the
 * way in, so a sender that predates the change keeps working rather than
 * arriving as an empty file.
 */
function unwire(payload: string | number[]): Uint8Array<ArrayBuffer> {
  if (typeof payload !== "string") return new Uint8Array(payload);
  const binary = atob(payload);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

function guessType(name: string): string {
  const extension = name.toLowerCase().split(".").pop() ?? "";
  if (extension === "pdf") return "application/pdf";
  if (extension === "png") return "image/png";
  if (extension === "webp") return "image/webp";
  return "image/jpeg";
}

/* ---------- form presets ---------- */

export async function listPresets(): Promise<LoadedPresets> {
  if (!isDesktop()) requireDesktop("Reading the presets folder");
  return invoke<LoadedPresets>("list_presets", {});
}

export async function savePreset(preset: Preset): Promise<LoadedPresets> {
  if (!isDesktop()) requireDesktop("Saving a preset");
  return invoke<LoadedPresets>("save_preset", { preset });
}

/** Drop your version. A bundled preset it replaced comes back. */
export async function deletePreset(id: string): Promise<LoadedPresets> {
  if (!isDesktop()) requireDesktop("Deleting a preset");
  return invoke<LoadedPresets>("delete_preset", { id });
}

export async function checkPreset(file: File, preset: Preset): Promise<PresetReport> {
  if (!isDesktop()) requireDesktop("Checking a file against a preset");
  const bytes = await handOver(file);
  return invoke<PresetReport>("check_preset", { request: { bytes, preset } });
}

export async function fixForPreset(file: File, preset: Preset): Promise<PresetFixResult> {
  if (!isDesktop()) requireDesktop("Fixing a file for a form");
  const bytes = await handOver(file);
  return invoke<PresetFixResult>("fix_preset", {
    request: { bytes, name: file.name, preset },
  });
}

export async function runBatch(
  files: File[],
  op: BatchOp,
  onStep: (step: BatchStep, index: number, total: number) => void,
): Promise<BatchResult> {
  if (!isDesktop()) requireDesktop("Batch processing");
  await invoke("batch_start", { op, names: files.map((f) => f.name) });
  try {
    for (const [index, file] of files.entries()) {
      const bytes = await handOver(file);
      const step = await invoke<BatchStep>("batch_item", { name: file.name, bytes });
      onStep(step, index, files.length);
      // Stopped. The rest would only be sent across to be handed straight
      // back, and on a folder of photos that is a lot of bytes for nothing;
      // the run accounts for them by name at the end instead.
      if (step.outcome.state === "skipped") break;
    }
  } catch (e) {
    // Close the run even when it breaks, so the next one starts clean and
    // whatever did get written is still recorded.
    await invoke<BatchResult>("batch_finish").catch(() => undefined);
    throw e;
  }
  return invoke<BatchResult>("batch_finish");
}

export async function cancelBatch(): Promise<boolean> {
  if (!isDesktop()) return false;
  return invoke<boolean>("cancel_batch", {});
}

export async function pdfToImages(
  file: File,
  maxPx: number | null,
  quality = 88,
): Promise<ExportedPageResult[]> {
  if (!isDesktop()) requireDesktop("Exporting pages");
  const bytes = await handOver(file);
  return invoke<ExportedPageResult[]>("pdf_to_images", {
    request: { bytes: bytes, name: file.name, maxPx, quality },
  });
}

export async function transformImage(
  file: File,
  op: TransformOp,
  options: TransformOptions,
): Promise<TransformResult> {
  if (!isDesktop()) requireDesktop("Image tools");
  const bytes = await handOver(file);
  return invoke<TransformResult>("transform_image", {
    request: { bytes: bytes, name: file.name, op, options },
  });
}

/** Read a PDF's protection without changing it. */
export async function pdfSecurity(file: File): Promise<SecurityInfo | null> {
  if (!isDesktop()) return null;
  const bytes = await handOver(file);
  return invoke<SecurityInfo>("pdf_security", { bytes: bytes });
}

export async function protectPdf(file: File, settings: Protection): Promise<SecurityResult> {
  if (!isDesktop()) requireDesktop("Protecting a PDF");
  const bytes = await handOver(file);
  return invoke<SecurityResult>("protect_pdf", {
    request: { bytes: bytes, name: file.name, settings },
  });
}

export async function unlockPdf(file: File, password: string | null): Promise<SecurityResult> {
  if (!isDesktop()) requireDesktop("Unlocking a PDF");
  const bytes = await handOver(file);
  return invoke<SecurityResult>("unlock_pdf", {
    request: { bytes: bytes, name: file.name, password },
  });
}

export async function watermarkPdf(
  file: File,
  pages: string | null,
  options: WatermarkOptions,
): Promise<WatermarkResult> {
  if (!isDesktop()) requireDesktop("Watermarking");
  const bytes = await handOver(file);
  return invoke<WatermarkResult>("watermark_pdf", {
    request: { bytes: bytes, name: file.name, pages, options },
  });
}

export async function numberPages(
  file: File,
  pages: string | null,
  options: PageNumberOptions,
): Promise<NumberResult> {
  if (!isDesktop()) requireDesktop("Page numbers");
  const bytes = await handOver(file);
  return invoke<NumberResult>("number_pages", {
    request: { bytes: bytes, name: file.name, pages, options },
  });
}

export async function cropPdf(
  file: File,
  pages: string | null,
  spec: CropSpec,
): Promise<CropResult> {
  if (!isDesktop()) requireDesktop("Cropping a PDF");
  const bytes = await handOver(file);
  return invoke<CropResult>("crop_pdf", {
    request: { bytes: bytes, name: file.name, pages, spec },
  });
}

export async function watermarkImage(
  file: File,
  mark: ImageMark,
  options: ImageWatermarkOptions,
): Promise<TransformResult> {
  if (!isDesktop()) requireDesktop("Watermarking");
  const bytes = await handOver(file);
  return invoke<TransformResult>("watermark_image", {
    request: { bytes: bytes, name: file.name, mark, options },
  });
}

export async function repairPdf(file: File, check: boolean): Promise<RepairResult> {
  if (!isDesktop()) requireDesktop("Repairing a PDF");
  const bytes = await handOver(file);
  return invoke<RepairResult>("repair_pdf", {
    request: { bytes: bytes, name: file.name, check },
  });
}

export async function pdfToMarkdown(
  file: File,
  options: MarkdownOptions,
): Promise<MarkdownResult> {
  if (!isDesktop()) requireDesktop("Reading a PDF");
  const bytes = await handOver(file);
  return invoke<MarkdownResult>("pdf_to_markdown", {
    request: { bytes: bytes, name: file.name, options },
  });
}

export async function comparePdfs(
  before: File,
  after: File,
  name: string,
): Promise<CompareResult> {
  if (!isDesktop()) requireDesktop("Comparing PDFs");
  // One at a time rather than both at once: this is the one call that holds
  // two whole documents, and the whole point of handing them over in pieces
  // is that the second one does not have to wait in memory for the first.
  const a = await handOver(before);
  const b = await handOver(after);
  const result = await invoke<CompareResult>("compare_pdfs", {
    request: { before: a, after: b, name },
  });
  // The engine returns a list; the screen shows one line of context.
  return { ...result, note: result.notes.join(" ") || undefined };
}
