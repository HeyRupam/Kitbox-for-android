import { useState } from "react";

import { Icon, ICONS } from "../components/Icon";
import { formatSize, htmlToImage, htmlToPdf, shareOutput } from "../lib/bridge";
import type {
  HtmlPageSetup,
  HtmlResult,
  HtmlShotResult,
  HtmlShotSetup,
  HtmlSource,
} from "../lib/types";

/** What to make of the page. Both tiles land here; this is which one. */
export type HtmlOutput = "pdf" | "image";

/**
 * A web page, or markup of your own, saved as a PDF or as one long picture.
 *
 * One screen for both tiles, the way the Windows one is: the address, the
 * markup box and the settle wait are the same work either way, and only what
 * gets drawn onto differs. The switch at the top is the tool you are in, and
 * the tile you arrived from sets it.
 *
 * Narrower than the Windows screen in one respect only: that one also offers
 * a local `.html` file by path, which a phone cannot give an app.
 */
export function Html({ onBack, output }: { onBack: () => void; output: HtmlOutput }) {
  const [kind, setKind] = useState<HtmlOutput>(output);
  const [mode, setMode] = useState<"url" | "markup">("url");
  const [url, setUrl] = useState("");
  const [markup, setMarkup] = useState("");

  const [size, setSize] = useState("a4");
  const [landscape, setLandscape] = useState(false);
  const [margin, setMargin] = useState(0.4);
  const [backgrounds, setBackgrounds] = useState(true);

  const [width, setWidth] = useState(1200);
  const [fullPage, setFullPage] = useState(true);
  const [viewport, setViewport] = useState(900);
  const [format, setFormat] = useState<"png" | "jpeg">("png");
  const [quality, setQuality] = useState(90);

  const [paper, setPaper] = useState<HtmlResult | null>(null);
  const [shot, setShot] = useState<HtmlShotResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const source = (): HtmlSource | null => {
    if (mode === "url") {
      const trimmed = url.trim();
      return trimmed ? { kind: "url", value: trimmed } : null;
    }
    return markup.trim() ? { kind: "html", value: markup } : null;
  };

  /** Switching tools clears a result that belonged to the other one. */
  const chooseKind = (next: HtmlOutput) => {
    setKind(next);
    setPaper(null);
    setShot(null);
    setError(null);
  };

  const run = async () => {
    const chosen = source();
    if (!chosen) return;
    setBusy(true);
    setError(null);
    setPaper(null);
    setShot(null);
    const name = mode === "url" ? nameFromUrl(url) : "page.html";
    try {
      if (kind === "pdf") {
        const setup: HtmlPageSetup = {
          size,
          landscape,
          margin,
          backgrounds,
          scale: 1,
          // Android's renderer has no margin headers, and the command says so
          // in its warnings rather than this screen pretending to offer it.
          headerAndFooter: false,
          settleMs: 400,
        };
        setPaper(await htmlToPdf(chosen, name, setup));
      } else {
        const setup: HtmlShotSetup = {
          width,
          fullPage,
          viewport,
          backgrounds,
          scale: 1,
          format,
          quality,
          settleMs: 400,
        };
        setShot(await htmlToImage(chosen, name, setup));
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const ready = source() !== null && !busy;
  const result = kind === "pdf" ? paper : shot;

  return (
    <div className="col" style={{ gap: 16 }}>
      <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
        <button type="button" className="raised-sm btn" onClick={onBack} aria-label="Back">
          <Icon path={ICONS.back} size={18} strokeWidth={2} />
        </button>
        <div className="col" style={{ gap: 2 }}>
          <span className="section-heading" style={{ fontSize: 10.5 }}>
            Convert
          </span>
          <h1 className="display" style={{ fontSize: 24 }}>
            {kind === "pdf" ? "HTML to PDF" : "HTML to image"}
          </h1>
        </div>
      </div>

      <div className="segmented row" style={{ alignSelf: "stretch" }}>
        {(["pdf", "image"] as const).map((k) => (
          <button
            key={k}
            type="button"
            className={kind === k ? "is-on" : undefined}
            onClick={() => chooseKind(k)}
          >
            {k === "pdf" ? "To a PDF" : "To an image"}
          </button>
        ))}
      </div>

      <div className="segmented row" style={{ alignSelf: "stretch" }}>
        {(["url", "markup"] as const).map((m) => (
          <button
            key={m}
            type="button"
            className={mode === m ? "is-on" : undefined}
            onClick={() => setMode(m)}
          >
            {m === "url" ? "A web address" : "Your own markup"}
          </button>
        ))}
      </div>

      {mode === "url" ? (
        <div className="pressed col" style={{ borderRadius: 18, padding: 16, gap: 8 }}>
          <span className="section-heading" style={{ fontSize: 10.5 }}>
            Address
          </span>
          <input
            type="url"
            inputMode="url"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            placeholder="https://example.com/article"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            style={inputStyle}
          />
          <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.5 }}>
            This is the one thing in Kitbox that goes to the internet. Everything else works
            with no connection at all.
          </span>
        </div>
      ) : (
        <div className="pressed col" style={{ borderRadius: 18, padding: 16, gap: 8 }}>
          <span className="section-heading" style={{ fontSize: 10.5 }}>
            Markup
          </span>
          <textarea
            placeholder="<h1>An invoice</h1>"
            value={markup}
            onChange={(e) => setMarkup(e.target.value)}
            rows={8}
            spellCheck={false}
            style={{ ...inputStyle, fontFamily: "var(--font-mono, ui-monospace, monospace)", resize: "vertical" }}
          />
        </div>
      )}

      {kind === "pdf" ? (
        <div className="pressed col" style={{ borderRadius: 18, padding: 16, gap: 14 }}>
          <span className="section-heading" style={{ fontSize: 10.5 }}>
            The page
          </span>

          <div className="segmented row">
            {(["a4", "letter", "legal"] as const).map((s) => (
              <button
                key={s}
                type="button"
                className={size === s ? "is-on" : undefined}
                onClick={() => setSize(s)}
              >
                {s === "a4" ? "A4" : s === "letter" ? "Letter" : "Legal"}
              </button>
            ))}
          </div>

          <div className="segmented row">
            <button
              type="button"
              className={!landscape ? "is-on" : undefined}
              onClick={() => setLandscape(false)}
            >
              Portrait
            </button>
            <button
              type="button"
              className={landscape ? "is-on" : undefined}
              onClick={() => setLandscape(true)}
            >
              Landscape
            </button>
          </div>

          <label className="col" style={{ gap: 6 }}>
            <span style={{ fontSize: 12.5 }}>Margin: {margin.toFixed(2)} in</span>
            <input
              type="range"
              min={0}
              max={1.5}
              step={0.05}
              value={margin}
              onChange={(e) => setMargin(Number(e.target.value))}
            />
          </label>

          <label className="row" style={{ gap: 10, alignItems: "center" }}>
            <input
              type="checkbox"
              checked={backgrounds}
              onChange={(e) => setBackgrounds(e.target.checked)}
            />
            <span style={{ fontSize: 12.5 }}>Keep background colours and images</span>
          </label>
        </div>
      ) : (
        <div className="pressed col" style={{ borderRadius: 18, padding: 16, gap: 14 }}>
          <span className="section-heading" style={{ fontSize: 10.5 }}>
            The picture
          </span>

          <div className="col" style={{ gap: 6 }}>
            <span style={{ fontSize: 12.5 }}>Width: {width} px</span>
            <div className="segmented row">
              {WIDTHS.map((w) => (
                <button
                  key={w.px}
                  type="button"
                  className={width === w.px ? "is-on" : undefined}
                  onClick={() => setWidth(w.px)}
                >
                  {w.label}
                </button>
              ))}
            </div>
            <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.5 }}>
              The page is laid out at this width, so a narrow one gets the mobile version of
              a site and a wide one gets the desktop version.
            </span>
          </div>

          <div className="segmented row">
            <button
              type="button"
              className={fullPage ? "is-on" : undefined}
              onClick={() => setFullPage(true)}
            >
              The whole page
            </button>
            <button
              type="button"
              className={!fullPage ? "is-on" : undefined}
              onClick={() => setFullPage(false)}
            >
              First screenful
            </button>
          </div>

          <label className="col" style={{ gap: 6 }}>
            <span style={{ fontSize: 12.5 }}>Screen height: {viewport} px</span>
            <input
              type="range"
              min={400}
              max={2000}
              step={20}
              value={viewport}
              onChange={(e) => setViewport(Number(e.target.value))}
            />
            <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.5 }}>
              {fullPage
                ? "How tall the page believes the screen is, which is what a full-height banner fills."
                : "The height of the picture, and how tall the page believes the screen is."}
            </span>
          </label>

          <div className="segmented row">
            {(["png", "jpeg"] as const).map((f) => (
              <button
                key={f}
                type="button"
                className={format === f ? "is-on" : undefined}
                onClick={() => setFormat(f)}
              >
                {f === "png" ? "PNG" : "JPEG"}
              </button>
            ))}
          </div>

          {format === "jpeg" && (
            <label className="col" style={{ gap: 6 }}>
              <span style={{ fontSize: 12.5 }}>Quality: {quality}</span>
              <input
                type="range"
                min={50}
                max={100}
                step={5}
                value={quality}
                onChange={(e) => setQuality(Number(e.target.value))}
              />
            </label>
          )}

          <label className="row" style={{ gap: 10, alignItems: "center" }}>
            <input
              type="checkbox"
              checked={backgrounds}
              onChange={(e) => setBackgrounds(e.target.checked)}
            />
            <span style={{ fontSize: 12.5 }}>Keep background colours and images</span>
          </label>
        </div>
      )}

      <button
        type="button"
        className="btn btn-primary"
        style={{ minHeight: 52, borderRadius: 18, fontSize: 14.5, fontWeight: 700 }}
        disabled={!ready}
        onClick={run}
      >
        {busy ? "Rendering…" : kind === "pdf" ? "Save as PDF" : "Save as an image"}
      </button>

      {error && (
        <div className="pressed col" style={{ borderRadius: 18, padding: 16, gap: 8 }}>
          <span className="row" style={{ gap: 8, fontSize: 13, fontWeight: 600 }}>
            <Icon path={ICONS.warning} size={16} strokeWidth={2} />
            Something went wrong
          </span>
          <span style={{ fontSize: 12, color: "var(--text-subtle)", lineHeight: 1.5 }}>{error}</span>
        </div>
      )}

      {result && (
        <div className="raised col" style={{ borderRadius: 20, padding: 18, gap: 10 }}>
          <span className="display" style={{ fontSize: 20 }}>
            {paper && kind === "pdf"
              ? `${paper.pages} page${paper.pages === 1 ? "" : "s"}, ${formatSize(paper.size)}`
              : shot
                ? `${shot.width} x ${shot.height} px, ${formatSize(shot.size)}`
                : ""}
          </span>
          <span style={{ fontSize: 12, color: "var(--text-subtle)", lineHeight: 1.6 }}>
            {result.note}
          </span>
          {result.warnings.map((w) => (
            <span key={w} style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.5 }}>
              {w}
            </span>
          ))}
          <button
            type="button"
            className="raised-sm btn"
            style={{ alignSelf: "flex-start", minHeight: 44 }}
            onClick={() => shareOutput(result.outputPath)}
          >
            <Icon path={ICONS.save} size={16} strokeWidth={2} />
            Share
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * The widths worth offering.
 *
 * Phone and desktop rather than a free number box, because the number that
 * matters is which layout a site decides to serve, and these are either side
 * of every breakpoint anyone uses.
 */
const WIDTHS = [
  { px: 390, label: "Phone" },
  { px: 800, label: "800" },
  { px: 1200, label: "1200" },
  { px: 1600, label: "1600" },
];

/** A filename from an address, so the result is not always "page.pdf". */
function nameFromUrl(raw: string): string {
  try {
    const parsed = new URL(raw.trim());
    const last = parsed.pathname.split("/").filter(Boolean).pop();
    const stem = (last || parsed.hostname).replace(/\.[a-z0-9]+$/i, "");
    return `${stem || "page"}.html`;
  } catch {
    return "page.html";
  }
}

const inputStyle: React.CSSProperties = {
  background: "transparent",
  border: "none",
  outline: "none",
  color: "var(--text)",
  fontSize: 14,
  width: "100%",
  /*
   * These sit in a plain `.pressed` box rather than a `.field`, so the
   * stylesheet's 44px floor for a field's input never reached them and the
   * address bar came out 16px tall — on the one screen whose whole job is
   * typing a URL. The textarea below is taller than this and unaffected.
   */
  minHeight: 44,
};
