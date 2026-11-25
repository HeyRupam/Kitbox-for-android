import { useState } from "react";

import { Icon, ICONS } from "../components/Icon";
import { formatSize, htmlToPdf, shareOutput } from "../lib/bridge";
import type { HtmlPageSetup, HtmlResult, HtmlSource } from "../lib/types";

/**
 * A web page, or markup of your own, saved as a PDF.
 *
 * Narrower than the Windows screen on purpose. That one also offers a local
 * `.html` file by path, which a phone cannot give an app, and a screenshot
 * half that needs a second engine call Android does not expose. What is here
 * is the part that works, rather than a fuller screen with dead controls.
 */
export function Html({ onBack }: { onBack: () => void }) {
  const [mode, setMode] = useState<"url" | "markup">("url");
  const [url, setUrl] = useState("");
  const [markup, setMarkup] = useState("");

  const [size, setSize] = useState("a4");
  const [landscape, setLandscape] = useState(false);
  const [margin, setMargin] = useState(0.4);
  const [backgrounds, setBackgrounds] = useState(true);

  const [result, setResult] = useState<HtmlResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const source = (): HtmlSource | null => {
    if (mode === "url") {
      const trimmed = url.trim();
      return trimmed ? { kind: "url", value: trimmed } : null;
    }
    return markup.trim() ? { kind: "html", value: markup } : null;
  };

  const run = async () => {
    const chosen = source();
    if (!chosen) return;
    setBusy(true);
    setError(null);
    setResult(null);
    try {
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
      const name = mode === "url" ? nameFromUrl(url) : "page.html";
      setResult(await htmlToPdf(chosen, name, setup));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const ready = source() !== null && !busy;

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
            HTML to PDF
          </h1>
        </div>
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

      <button
        type="button"
        className="btn btn-primary"
        style={{ minHeight: 52, borderRadius: 18, fontSize: 14.5, fontWeight: 700 }}
        disabled={!ready}
        onClick={run}
      >
        {busy ? "Rendering…" : "Save as PDF"}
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
            {result.pages} page{result.pages === 1 ? "" : "s"}, {formatSize(result.size)}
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
};
