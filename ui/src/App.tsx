import { useCallback, useEffect, useState } from "react";

import { Icon, ICONS } from "./components/Icon";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { BottomNav } from "./components/BottomNav";
import { Home } from "./screens/Home";
import { Compress } from "./screens/Compress";
import { Html, type HtmlOutput } from "./screens/Html";
import { Pages } from "./screens/Pages";
import { Merge } from "./screens/Merge";
import { ToPdf } from "./screens/ToPdf";
import { Transform, type TransformTool } from "./screens/Transform";
import { Security, type SecurityMode } from "./screens/Security";
import { Watermark } from "./screens/Watermark";
import { Numbers } from "./screens/Numbers";
import { CropPdf } from "./screens/CropPdf";
import { Repair } from "./screens/Repair";
import { Markdown } from "./screens/Markdown";
import { Compare } from "./screens/Compare";
import { Scan } from "./screens/Scan";
import { Sign } from "./screens/Sign";
import { Redact } from "./screens/Redact";
import { Forms } from "./screens/Forms";
import { Annotate } from "./screens/Annotate";
import { Ocr } from "./screens/Ocr";
import { Cutout } from "./screens/Cutout";
import { Upscale } from "./screens/Upscale";
import { Faces } from "./screens/Faces";
import { Editor } from "./screens/Editor";
import { Archive } from "./screens/Archive";
import { Batch } from "./screens/Batch";
import { Meme } from "./screens/Meme";
import { Gallery } from "./screens/Gallery";
import { Settings } from "./screens/Settings";
import { Recipes } from "./screens/Recipes";
import { Presets } from "./screens/Presets";
import { categoriesFor, findTool, TOOLS, type Surface } from "./lib/tools";
import type { BatchOutcome, Preset, ShellRun } from "./lib/types";
import { filesFromShell, isDesktop, onShellRun, takeOpening, takeShellRun } from "./lib/bridge";
import { usePhone } from "./lib/usePhone";

export type Screen =
  | { name: "home" }
  | { name: "tool"; toolId: string }
  | { name: "gallery" }
  | { name: "presets" }
  | { name: "recipes" }
  | { name: "settings" };

const ACCENTS = ["#c2410c", "#1d4ed8", "#0f766e", "#7c3aed"];

/** What to call a screen that is not a tool, when one stops. */
const SCREEN_NAMES: Record<Screen["name"], string> = {
  home: "The tool list",
  tool: "This tool",
  gallery: "History",
  presets: "Form presets",
  recipes: "Recipes",
  settings: "Settings",
};

/** Tools that share the page workspace. */
const PAGE_TOOLS = [
  "pdf-organize",
  "pdf-remove-pages",
  "pdf-extract-pages",
  "pdf-rotate",
  "pdf-split",
  "pdf-to-jpg",
];

/** Everything with a real screen behind it. */
/** Image tools that share the transform workspace. */
const TRANSFORM_TOOLS: Record<string, TransformTool> = {
  "image-resize": "resize",
  "image-crop": "crop",
  "image-rotate": "rotate",
  "image-to-jpg": "convert",
  "image-from-jpg": "convert",
};

/** The two password tools share one workspace. */
const SECURITY_TOOLS: Record<string, SecurityMode> = {
  "pdf-protect": "protect",
  "pdf-unlock": "unlock",
};

/** The two tiles the one HTML screen stands behind, and which half each is. */
const HTML_TOOLS: Record<string, HtmlOutput> = {
  "pdf-from-html": "pdf",
  "image-from-html": "image",
};

/**
 * Which tools have a screen behind them.
 *
 * Derived from the tiles' own `status` rather than listed again here. Keeping
 * two lists meant five finished tools sat on the home screen wearing a "Soon"
 * badge, unreachable, because only this one got updated.
 */
const BUILT: string[] = TOOLS.filter((t) => t.status === "ready").map((t) => t.id);

export function App() {
  const phone = usePhone();
  const [screen, setScreen] = useState<Screen>({ name: "home" });

  /** Open a screen, and give the back gesture something to unwind. */
  const openScreen = useCallback((next: Screen) => {
    setScreen(next);
    if (next.name !== "home") window.history.pushState({ kitbox: next.name }, "");
  }, []);

  /** Leave the current screen the same way the system back would. */
  const goHome = useCallback(() => {
    if (window.history.state?.kitbox) window.history.back();
    else setScreen({ name: "home" });
  }, []);
  const [surface, setSurface] = useState<Surface>("images");
  const [category, setCategory] = useState<string>("all");
  const [files, setFiles] = useState<File[]>([]);
  /** A preset chosen on the presets screen, handed to Compress when it opens. */
  const [pendingPreset, setPendingPreset] = useState<Preset | null>(null);
  /** What the Windows right-click menu did, if the app was opened that way. */
  const [handed, setHanded] = useState<
    { summary: string; outcomes: BatchOutcome[]; paths: string[] } | null
  >(null);
  const [accent, setAccent] = useState(ACCENTS[0]);

  useEffect(() => {
    document.documentElement.style.setProperty("--accent", accent);
  }, [accent]);

  const openTool = useCallback((toolId: string, incoming?: File[]) => {
    if (incoming?.length) setFiles(incoming);
    openScreen({ name: "tool", toolId });
  }, []);

  // Files dropped anywhere outside a screen that handles them land on the
  // matching compress tool, which is what people want nine times out of ten.
  const acceptFiles = useCallback(
    (dropped: File[]) => {
      if (!dropped.length) return;
      const pdf = dropped[0].name.toLowerCase().endsWith(".pdf");
      setSurface(pdf ? "pdf" : "images");
      openTool(pdf ? "pdf-compress" : "image-compress", dropped);
    },
    [openTool],
  );

  // A right-click in Explorer either hands over a finished job to show, or
  // the files themselves to work on. Both can arrive before this screen has
  // mounted — the app was started by the menu — so the first look is a
  // question rather than a subscription.
  const acceptShellRun = useCallback(
    (run: ShellRun) => {
      if (run.kind === "open") {
        acceptFiles(filesFromShell(run));
        return;
      }
      setHanded({ summary: run.summary, outcomes: run.outcomes, paths: run.paths });
      setSurface("images");
      openScreen({ name: "tool", toolId: "image-batch" });
    },
    [acceptFiles],
  );

  // Something a screen could not have said for itself.
  //
  // Handing a file over happens inside `bridge`, below forty screens that
  // each have their own result card and no place for a sentence about the
  // file on the way in. The one case so far is a photograph too large to
  // open, which Kitbox shrinks rather than refuses - and which it should
  // obviously say, since the picture it worked from is not the one you
  // chose. It clears itself; nothing here is an error.
  const [note, setNote] = useState<string | null>(null);
  useEffect(() => {
    const hear = (e: Event) => {
      setNote(String((e as CustomEvent).detail ?? ""));
      window.clearTimeout(hear.timer);
      hear.timer = window.setTimeout(() => setNote(null), 9000);
    };
    hear.timer = 0 as unknown as number;
    window.addEventListener("kitbox-note", hear);
    return () => {
      window.clearTimeout(hear.timer);
      window.removeEventListener("kitbox-note", hear);
    };
  }, []);

  // A launcher shortcut or the Quick Settings tile: a tool to open, and no
  // files to open it with. The id is checked against the tiles before
  // anything happens - the activity is exported, so any app on the phone can
  // ask for any tool, and one that is not built would open onto nothing.
  const askOpening = useCallback(() => {
    takeOpening()
      .then((id) => {
        if (!id) return;
        const tool = TOOLS.find((t) => t.id === id && t.status === "ready");
        if (!tool) return;
        setSurface(tool.surface);
        openTool(tool.id);
      })
      .catch(() => undefined);
  }, [openTool]);

  useEffect(() => {
    let stop: (() => void) | undefined;
    const ask = () => {
      takeShellRun()
        .then((run) => run && acceptShellRun(run))
        .catch(() => undefined);
      askOpening();
    };

    ask();
    onShellRun(acceptShellRun)
      .then((unlisten) => {
        stop = unlisten;
      })
      .catch(() => undefined);

    // A share that arrives while Kitbox is already open lands in the
    // activity's onNewIntent, which stages the files and nothing more - there
    // is no way from Kotlin into a running page, and inventing one would mean
    // a plugin and a channel for a single event. Coming back to the
    // foreground is the signal instead, and asking costs one call that
    // almost always finds nothing.
    //
    // Both events, because which of them the webview gets on resume is the
    // activity's business rather than ours, and `ask` taking at most once
    // makes a double fire harmless.
    const onReturn = () => {
      if (document.visibilityState === "visible") ask();
    };
    document.addEventListener("visibilitychange", onReturn);
    window.addEventListener("focus", onReturn);

    return () => {
      stop?.();
      document.removeEventListener("visibilitychange", onReturn);
      window.removeEventListener("focus", onReturn);
    };
  }, [acceptShellRun, askOpening]);

  // Android's back gesture is the only way back on a phone, and the system
  // closes the app when the page has nowhere to go. Tauri's activity asks the
  // webview first, so one history entry per open screen is enough: back then
  // unwinds them one at a time. The in-app chevron asks the history to move
  // rather than setting state itself, so the two can never disagree about
  // where you are.
  useEffect(() => {
    const onPop = () => setScreen({ name: "home" });
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  const tool = screen.name === "tool" ? findTool(screen.toolId) : undefined;

  return (
    <div className={phone ? "app-shell app-shell-phone" : "app-shell"}>
      {/*
        The rail is 244px of a 390px screen, so on a phone it is not
        narrowed but replaced: its switch and categories move into Home,
        where there is width for them, and its destinations become the
        floating bar below. Above 840px nothing about the desktop changes.
      */}
      {!phone && (
      <Rail
        screen={screen}
        surface={surface}
        category={category}
        accent={accent}
        accents={ACCENTS}
        onSurface={(s) => {
          setSurface(s);
          setCategory("all");
          goHome();
        }}
        onCategory={(c) => {
          setCategory(c);
          goHome();
        }}
        onScreen={openScreen}
        onAccent={setAccent}
      />
      )}

      <main className="grow col" style={{ minWidth: 0 }}>
        {note && (
          <button
            type="button"
            className="raised row"
            onClick={() => setNote(null)}
            style={{
              alignItems: "flex-start",
              gap: 10,
              margin: "0 0 14px",
              padding: "12px 14px",
              borderRadius: 16,
              border: "none",
              textAlign: "left",
              font: "inherit",
              fontSize: 12.5,
              lineHeight: 1.5,
              color: "var(--text-subtle)",
              cursor: "pointer",
            }}
          >
            <Icon path={ICONS.warning} size={16} strokeWidth={2} />
            <span style={{ flex: 1 }}>{note}</span>
          </button>
        )}
        {/*
          One screen breaking should cost you that screen, not the window. The
          rail sits outside this, so even a screen that cannot draw at all
          leaves you somewhere to click.
        */}
        <ErrorBoundary
          what={tool?.name ?? SCREEN_NAMES[screen.name]}
          resetKey={screen.name === "tool" ? `tool:${screen.toolId}` : screen.name}
          onBack={goHome}
        >
        {screen.name === "home" && (
          <Home
            surface={surface}
            category={category}
            phone={phone}
            onOpenTool={openTool}
            onFiles={acceptFiles}
            onOpenGallery={() => openScreen({ name: "gallery" })}
            onSurface={(s) => {
              setSurface(s);
              setCategory("all");
            }}
            onCategory={setCategory}
            onOpenSettings={() => openScreen({ name: "settings" })}
          />
        )}

        {screen.name === "tool" && tool && (tool.id === "image-compress" || tool.id === "pdf-compress") && (
          <Compress
            files={files}
            onFiles={setFiles}
            onBack={goHome}
            startPreset={pendingPreset}
            startsPdf={tool.id === "pdf-compress"}
          />
        )}

        {screen.name === "tool" && tool && PAGE_TOOLS.includes(tool.id) && (
          <Pages files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-from-jpg" && (
          <ToPdf files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "image-meme" && (
          <Meme files={files} onFiles={setFiles} onBack={goHome} />
        )}
        {screen.name === "tool" &&
          tool &&
          (tool.id === "image-batch" || tool.id === "pdf-batch") && (
            <Batch
              files={files}
              onFiles={setFiles}
              handed={handed}
              onBack={() => {
                setHanded(null);
                goHome();
              }}
            />
          )}

        {screen.name === "tool" && tool && tool.id === "pdf-to-pdfa" && (
          <Archive files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "image-editor" && (
          <Editor files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "image-blur-face" && (
          <Faces files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "image-upscale" && (
          <Upscale files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "image-removebg" && (
          <Cutout files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-ocr" && (
          <Ocr files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-annotate" && (
          <Annotate files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-forms" && (
          <Forms files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-redact" && (
          <Redact files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-sign" && (
          <Sign files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-scan" && (
          <Scan files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-compare" && (
          <Compare onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-to-markdown" && (
          <Markdown files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-repair" && (
          <Repair files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-crop" && (
          <CropPdf files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-page-numbers" && (
          <Numbers files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && (tool.id === "pdf-watermark" || tool.id === "image-watermark") && (
          <Watermark files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && SECURITY_TOOLS[tool.id] && (
          <Security
            mode={SECURITY_TOOLS[tool.id]}
            files={files}
            onFiles={setFiles}
            onBack={goHome}
          />
        )}

        {screen.name === "tool" && tool && TRANSFORM_TOOLS[tool.id] && (
          <Transform
            tool={TRANSFORM_TOOLS[tool.id]}
            files={files}
            onFiles={setFiles}
            onBack={goHome}
          />
        )}

        {screen.name === "tool" && tool && tool.id === "pdf-merge" && (
          <Merge files={files} onFiles={setFiles} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && HTML_TOOLS[tool.id] && (
          <Html output={HTML_TOOLS[tool.id]} onBack={goHome} />
        )}

        {screen.name === "tool" && tool && !BUILT.includes(tool.id) && (
          <NotBuiltYet name={tool.name} onBack={goHome} />
        )}

        {screen.name === "gallery" && <Gallery onBack={goHome} />}

        {screen.name === "recipes" && <Recipes onBack={goHome} />}

        {screen.name === "settings" && <Settings onBack={goHome} />}

        {screen.name === "presets" && (
          <Presets
            onBack={goHome}
            onUse={(preset) => {
              // Carried across rather than re-picked: you chose it here, and
              // choosing it again on the next screen is a step for nothing.
              setPendingPreset(preset);
              setSurface(preset.kind === "pdf" ? "pdf" : "images");
              openTool(preset.kind === "pdf" ? "pdf-compress" : "image-compress");
            }}
          />
        )}
        </ErrorBoundary>
      </main>

      {phone && <BottomNav screen={screen} onScreen={openScreen} />}
    </div>
  );
}

function Rail({
  screen,
  surface,
  category,
  accent,
  accents,
  onSurface,
  onCategory,
  onScreen,
  onAccent,
}: {
  screen: Screen;
  surface: Surface;
  category: string;
  accent: string;
  accents: string[];
  onSurface: (s: Surface) => void;
  onCategory: (c: string) => void;
  onScreen: (s: Screen) => void;
  onAccent: (c: string) => void;
}) {
  const cats = categoriesFor(surface);
  const total = cats.reduce((n, c) => n + c.tools.length, 0);
  const entries = [{ id: "all", name: "All tools", count: total }].concat(
    cats.map((c) => ({ id: c.id, name: c.name, count: c.tools.length })),
  );

  return (
    <nav
      className="raised col"
      aria-label="Tools"
      style={{
        flex: "0 0 244px",
        borderRadius: "var(--r-panel)",
        padding: "22px 16px",
        gap: 20,
      }}
    >
      <div className="row" style={{ gap: 12, padding: "0 6px" }}>
        <div
          className="raised-sm"
          style={{
            width: 44,
            height: 44,
            borderRadius: 14,
            display: "grid",
            placeItems: "center",
          }}
        >
          <Icon path={ICONS.logo} size={22} color="var(--accent)" strokeWidth={2} />
        </div>
        <div className="col">
          <span className="display" style={{ fontSize: 20 }}>
            Kitbox
          </span>
          <span style={{ fontSize: 12, color: "var(--text-subtle)" }}>
            {isDesktop() ? "Offline toolkit" : "Preview in browser"}
          </span>
        </div>
      </div>

      <div
        className="pressed segmented"
        style={{ gridTemplateColumns: "1fr 1fr" }}
        role="group"
        aria-label="Which files"
      >
        {(["images", "pdf"] as Surface[]).map((s) => (
          <button
            key={s}
            type="button"
            aria-pressed={surface === s}
            className={surface === s ? "raised-sm" : undefined}
            onClick={() => onSurface(s)}
          >
            {s === "images" ? "Images" : "PDF"}
          </button>
        ))}
      </div>

      <div className="col grow scroll" style={{ gap: 6 }}>
        {entries.map((e) => {
          const active = screen.name === "home" && category === e.id;
          return (
            <button
              key={e.id}
              type="button"
              aria-pressed={active}
              className={active ? "pressed" : undefined}
              onClick={() => onCategory(e.id)}
              style={{
                borderRadius: 16,
                minHeight: 44,
                padding: "0 16px",
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                fontWeight: active ? 600 : 500,
                fontSize: 14,
                color: active ? "var(--text)" : "var(--text-muted)",
                textAlign: "left",
              }}
            >
              <span>{e.name}</span>
              <span
                style={{
                  fontSize: 12,
                  fontWeight: 600,
                  color: active ? "var(--accent)" : "var(--text-subtle)",
                }}
              >
                {e.count}
              </span>
            </button>
          );
        })}
      </div>

      <div className="divider" />

      <div className="col" style={{ gap: 2 }}>
        <RailLink
          icon={ICONS.history}
          label="History"
          active={screen.name === "gallery"}
          onClick={() => onScreen({ name: "gallery" })}
        />
        <RailLink
          icon={ICONS.badge}
          label="Form presets"
          active={screen.name === "presets"}
          onClick={() => onScreen({ name: "presets" })}
        />
        <RailLink
          icon={ICONS.grid}
          label="Recipes"
          active={screen.name === "recipes"}
          onClick={() => onScreen({ name: "recipes" })}
        />
        <RailLink
          icon={ICONS.settings}
          label="Settings"
          active={screen.name === "settings"}
          onClick={() => onScreen({ name: "settings" })}
        />
      </div>

      <div
        className="pressed col"
        style={{ borderRadius: 20, padding: 16, gap: 8 }}
      >
        <span style={{ fontSize: 13, fontWeight: 600 }}>Runs offline</span>
        <span style={{ fontSize: 12, lineHeight: 1.5, color: "var(--text-subtle)" }}>
          Nothing is uploaded. Your files never leave this device.
        </span>
        <div className="row" style={{ gap: 8, marginTop: 4 }}>
          {accents.map((c) => (
            <button
              key={c}
              type="button"
              aria-label={`Accent ${c}`}
              aria-pressed={accent === c}
              onClick={() => onAccent(c)}
              className={accent === c ? "pressed" : "raised-sm"}
              style={{
                width: 22,
                height: 22,
                borderRadius: "50%",
                background: accent === c ? undefined : c,
                display: "grid",
                placeItems: "center",
              }}
            >
              {accent === c && (
                <span
                  style={{ width: 10, height: 10, borderRadius: "50%", background: c }}
                />
              )}
            </button>
          ))}
        </div>
      </div>
    </nav>
  );
}

function RailLink({
  icon,
  label,
  active,
  onClick,
}: {
  icon: string;
  label: string;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={active}
      className={active ? "pressed" : undefined}
      style={{
        minHeight: 44,
        padding: "0 16px",
        display: "flex",
        alignItems: "center",
        gap: 12,
        fontSize: 14,
        borderRadius: 16,
        color: active ? "var(--text)" : "var(--text-muted)",
        fontWeight: active ? 600 : 500,
      }}
    >
      <Icon path={icon} size={18} strokeWidth={2} />
      {label}
    </button>
  );
}

/**
 * The screen behind a tile marked "soon".
 *
 * Nothing is marked "soon" today, so nothing reaches this: all forty tiles
 * have a screen. It stays because `BUILT` is derived from the tiles' own
 * status, and a tile added as "soon" tomorrow would otherwise open onto a
 * blank page.
 *
 * It used to name the reason - a browser engine, for the two HTML tools -
 * which was the right thing to say while that was the only reason there was.
 * A single screen cannot say that about a tool nobody has added yet, so if
 * you mark something "soon", give it its own sentence here rather than
 * letting this one stand in for it.
 */
function NotBuiltYet({ name, onBack }: { name: string; onBack: () => void }) {
  return (
    <div className="raised col" style={{ borderRadius: "var(--r-panel)", padding: 40, gap: 16 }}>
      <h1 className="display" style={{ fontSize: 26 }}>
        {name}
      </h1>
      <p style={{ color: "var(--text-subtle)", maxWidth: 520, lineHeight: 1.6 }}>
        This tile is here but the screen behind it is not built yet. Everything else you
        can see works.
      </p>
      <button type="button" className="raised-sm btn" style={{ alignSelf: "flex-start" }} onClick={onBack}>
        Back to all tools
      </button>
    </div>
  );
}
