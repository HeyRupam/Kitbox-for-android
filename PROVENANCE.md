# Where this came from

This repository is a clone of **Kitbox for Windows** at commit `873005f`,
taken on 2026-11-21. It is not a fork in the GitHub sense and not a fresh
start: the engine, the store, the CLI and the whole React interface arrived
here finished and tested, and the Android work is built on top of them.

The Windows repository is **frozen as far as this one is concerned**. Nothing
flows back. Its push URL is deliberately set to a string that is not a URL, so
`git push windows` fails rather than doing something regrettable:

    windows  C:/Projects/Multi-tools                     (fetch)
    windows  DISABLED_the_windows_repo_is_frozen         (push)

## Asking what Android changed

Because the history is real rather than a flattened copy, git answers this
directly and there is no manifest to keep in step:

```powershell
# everything this port has touched, by file
git diff --stat 873005f

# has the engine been modified since the copy?
git diff --stat 873005f -- crates/mt-core crates/mt-store

# what did a file look like on Windows?
git show 873005f:ui/src/screens/Compress.tsx
```

The expected answer to the second one is **two files**, and no more:

* `crates/mt-core/src/engine/image/watermark.rs` gains two Android font paths
  in its `FONT_CANDIDATES` list. That list is strings the shell resolves, not
  filesystem access, so the crate keeps its no-platform-dependencies rule.
* `crates/mt-core/src/engine/image/upscale.rs` has its cost estimate
  rewritten. The old one was area times a constant measured on a 16-thread
  desktop, and it was wrong twice: it ignored the margins the tiler feeds the
  model, and the constant described hardware this app never runs on. It
  promised 1.5 seconds for a picture that takes a phone 6.7. The new
  constants were measured on a Galaxy S25 FE and a test holds them to those
  measurements.

  This one is not an Android-only change — the estimate was wrong on Windows
  too, by less — so it is a fix the frozen repo would want if it ever
  unfreezes.

`crates/mt-store/src/lib.rs` differs too, and for the same reason: `ef9b7a6`
stopped retention sweeping the gallery it was tidying. That bug was never
about Android either; the Windows repo fixed it separately.

If that command ever shows more than those three files, something has gone
wrong and this is how you find out.

## What was removed, and when

`apps/desktop/` was Windows-only — WebView2 COM, the registry, global
shortcuts, folder watching. It stayed in the tree until `apps/android/`
existed and had taken what it needed from it, and was then deleted in its own
commit, so the history shows the move rather than a gap:

```powershell
# the Windows shell as it stood when this repo was taken
git show 873005f:apps/desktop/src-tauri/src/lib.rs

# everything that was in it
git ls-tree -r --name-only 873005f -- apps/desktop
```

It is still built and shipped from the Windows repository, which is where it
belongs and where it is still the reference for how a screen should look.

## The things that did not survive the port

Recorded here so the reason is not lost: the clipboard hotkey (Android has no
global hotkeys and no background clipboard access since Android 10), watched
folders (would need a permanent foreground service, and scoped storage makes
the idea unsound), and the Explorer context menu (replaced by the Android
share sheet, which is the same idea in Android's own grammar).
