# What's left

Everything in the plan is built and checked. Two things were decided against
rather than forgotten, and this is where that decision is written down so the
next person — probably you, months from now — does not have to work out
whether they were missed.

## The signing key

**Nothing can be installed by anyone else until this exists.**

There is no key in this project and never has been. Every APK built so far
has been signed with Android's published debug keystore, which is fine for
`adb install` onto your own phone and useless for anything else.

The machinery is all in place. `app/build.gradle.kts` reads
`keystore.properties` if it is there and signs the release with it; if it is
not there, `canSign` is false and the build produces an unsigned APK rather
than failing. That is deliberate — it means a clone builds for anyone and CI
needs no secrets. **README.md → "Signing a release"** has the `keytool`
invocation and the four properties to write.

`*.jks`, `*.keystore` and `keystore.properties` are all gitignored and must
stay that way.

### What to know before you make one

The key is an identity, not a build setting. Android refuses any update not
signed by the same key as the installed app, so:

* **Distributing the APK yourself** — direct download, a GitHub release, an
  APK sent to someone — means that key has to last as long as the app does.
  Lose it and nobody who installed it can ever update; they have to uninstall
  and lose their history.
* **Google Play** is gentler than that, and it is worth not confusing the
  two. New apps enrol in Play App Signing by default: Google holds the app
  signing key and you sign uploads with a separate *upload* key. A lost
  upload key can be reset by asking them. The catastrophic case is really
  about keys you hold yourself.

So: a key is needed the day someone other than you installs this, and not
before. Deferred on that basis, not overlooked.

## Flex gaps on a very old WebView

`minSdk` is 29 and the build targets `chrome74` so the bundle parses on a
stock Android 10 WebView — see the README for why that matters and what
happened when it did not. What the build target cannot fix is that **`gap`
on a flex container does nothing before Chrome 84**, and this interface uses
it throughout. Measured on an `api29` emulator: a 40px flex gap comes out 0,
while a 40px *grid* gap comes out 40.

Every screen works there. Everything on it just sits closer together than it
should.

Fixing it properly means replacing flex `gap` with margins across the whole
stylesheet and every inline `gap` in the screens — a large change with real
regression risk. Raising `minSdk` instead would shut out every Android 10 and
11 phone, including the large majority whose WebView *is* current and which
render perfectly today.

Neither is worth it for a cosmetic fault on a handset that has not taken an
update in five years. Left as is, on purpose.

## Not left, but not proven either

The Windows repository's **History** and **Recipes** screens were only ever
swept with an empty store, because the checkout they were tested in had no
history in it. Their populated layouts — the history grid, lineage,
thumbnails — have not been looked at. Worth an hour with a full database
before anyone calls that side finished.
