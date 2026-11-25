# Using Kitbox

The short version, for the person holding the phone rather than the one
reading the source. Everything here happens on the device; nothing is
uploaded, and there is no account.

## The thing it was built for

A form says *"photograph, JPG, between 20 and 50 KB"*. Open **Compress image**,
drop the photo in, choose **Between**, type `20` and `50`, press Compress. You
get a file inside that range and a note saying what it cost — "97% visually
identical" — rather than five exports and a guess.

If the form also pins the pixels ("200 × 230"), open **Form presets** instead,
find the one that matches, and press **Fix it for this form**. It crops, sizes
and compresses in one go, then checks its own work and shows you the list:

```
Format  JPG            wants JPG
Size    47 KB          wants 20 KB to 50 KB
Pixels  200×230 px     wants 200×230 px
```

The presets are starting points, not official rules. Boards change them. If
yours disagrees, press **Edit these numbers** and it stays edited.

## When you have a pile of files

**Batch** does one job to a whole folder — compress to a size, resize, convert,
or auto-fix. A file that cannot be read is reported by name and the rest carry
on.

**Recipes** are several steps saved as one: *crop to 200 × 230, then land it
between 20 and 50 KB*. Build it once, then drop files on it forever.

## Starting from where the file already is

You rarely need to open Kitbox first. **Share** a photograph to it from
Gallery, Files, your camera roll, a chat, or anything else with a share
button, and Kitbox opens on the right tool with the file already loaded.
Share several at once and they all arrive.

It works the other way too: every finished result has a **Share** button, for
sending that one file straight to the form, the chat or the mail it was made
for.

## Getting straight to a tool

**Long-press the Kitbox icon** for *Compress a photo*, *Compress a PDF* or
*Scan to PDF*, and it opens there rather than on the home screen.

There is also a **Quick Settings tile**. Pull down the panel, tap the pencil
or the gear to edit it, drag **Compress** in, and from then on compressing a
photo is two taps from anywhere. Android does not let an app add its own
tile, so that one-off drag is unavoidable.

Two things the Windows version has that a phone cannot:

* **No clipboard shortcut.** Android has no global hotkeys, and since Android
  10 an app in the background cannot read the clipboard at all. Sharing a
  screenshot to Kitbox is the nearest thing and takes about as long.
* **No watched folders.** There is no folder a phone app may simply watch, and
  doing it anyway would mean a permanent notification. Sharing from the app
  that made the file covers the same ground from the other end.

## Where things go

Into your own storage, so results turn up in Gallery and in Files by
themselves — pictures under **Pictures / Kitbox**, documents under
**Download / Kitbox**. No permission is asked for and none is needed: an app
may always hand over a file it made itself.

Nothing is ever overwritten — a second run of the same file becomes
`photo-kitbox-2.jpg`.

Kitbox also keeps its own copy, which is what History and Share read.

**History** keeps every file and the settings that made it, so the next time a
form asks for the same thing you can take the finished file instead of making
it again. Click a thumbnail to see where a file came from. Press **Run this
again** to apply a past job's settings to a new file.

It also means Kitbox is holding copies of your documents. Three ways to deal
with that:

* **Forget this** on any entry removes it and Kitbox's copy. The one in
  Pictures or Download is yours and stays.
* **Tidy up** clears entries whose file has gone, and stored copies nothing
  points at.
* **Let history forget** (Settings) drops the old ones on a schedule. It shows
  what it would take before you turn it on, and never touches a pinned entry.

## Things it will tell you rather than fake

* A size it cannot reach is reported, with what it managed and what would help
  — not quietly missed.
* A file padded to clear a form's *minimum* says so: part of it is filler.
* Redaction removes the text and then checks it is gone. What was removed is
  never written to history.
* Blurring faces reports how many it found, which is not a promise it found
  them all. Look at the result.
* Upscaling invents detail. It says so.

## If something goes wrong

A screen that fails says which screen and offers to try again — the rest of the
app keeps working. The file you were working on is untouched: everything
happens on a copy.

The models for OCR, background removal, upscaling and face blurring are
downloaded once, on first use, and the app tells you the size and source before
it fetches anything. That and the two HTML tools (**HTML to PDF** and **HTML to
image**, which fetch the page you ask for) are the only times Kitbox uses the
network. Give either of them your own markup instead of an address and nothing
leaves the phone.
