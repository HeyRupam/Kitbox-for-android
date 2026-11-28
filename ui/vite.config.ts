import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed port it can point the webview at, and it must fail
// loudly rather than silently moving if something else has the port.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // The form presets are imported from the engine crate, so the dev server
    // has to be allowed to read one level up. There is one copy of that file
    // and this is what keeps it that way.
    fs: { allow: [".."] },
  },
  build: {
    outDir: "dist",
    // The oldest WebView this app can be installed onto.
    //
    // `minSdk` is 29, and Android 10 shipped with WebView 74. It is usually
    // updated through Play long before anyone installs this, so a modern
    // phone is nowhere near the floor — but a device that never got those
    // updates is still one the manifest promises to run on.
    //
    // At `chrome110` it did not run on it. The bundle used `??` and `?.`,
    // Chrome 74 could not parse either, and the whole file failed before a
    // line of it executed: the window opened, the title was right, and the
    // page was blank with nothing in logcat. Measured on a stock `api29`
    // emulator image — `document.body.innerText` was empty and every screen
    // was missing.
    //
    // Nothing in here needs a newer runtime: the only modern APIs the bundle
    // reaches for are `createImageBitmap` and `OffscreenCanvas`, which are
    // Chrome 54 and 69. It was syntax alone, so this costs a slightly larger
    // bundle and nothing else.
    target: "chrome74",
    sourcemap: true,
  },
});
