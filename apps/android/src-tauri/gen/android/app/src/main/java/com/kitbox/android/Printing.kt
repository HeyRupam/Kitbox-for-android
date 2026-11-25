package com.kitbox.android

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.print.PrintAttributes
import android.print.pdf.PrintedPdfDocument
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Lay out a web page and draw it: into a PDF, or into one long image.
 *
 * This is the one tool that cannot live in `mt-core`, because laying out HTML
 * means a browser engine. The Windows shell calls WebView2's `PrintToPdf`.
 * Android has no equivalent call that a program may make on its own:
 *
 *  * `PrintManager.print` goes through the system print dialog, which puts a
 *    printer chooser in front of somebody who asked for a file.
 *  * `WebView.createPrintDocumentAdapter` is the right shape, but the two
 *    callbacks needed to drive it, `LayoutResultCallback` and
 *    `WriteResultCallback`, have package-private constructors. The usual
 *    workaround is to declare a subclass inside a hand-made `android.print`
 *    package; that compiles, and then fails at runtime, because the framework
 *    classes are loaded by a different classloader and package-private access
 *    is per runtime package rather than per name.
 *
 * So the page is drawn rather than printed: the WebView goes into the
 * activity's window behind everything, is laid out at the full height of the
 * document, and is drawn once. Both of those conditions are load-bearing, and
 * finding that out took four rounds of output that looked perfectly
 * plausible and was not.
 *
 * **The view has to be in a window.** Outside one it renders its first
 * screenful and then stops: every later scroll moves the page, reports that
 * it moved, and hands back the first screenful again when drawn. Seventeen
 * bands of a long document all came back as band one - at three widths,
 * three band heights, with a third of a second to settle between each, with
 * `View.scrollTo`, with `window.scrollTo`, and with both. There is no amount
 * of waiting that fixes it, because the frame that would carry the new
 * content is never produced. [MainActivity.get] exists for this.
 *
 * **It has to be laid out at the whole document's height.** Attached and one
 * screenful tall, it still only paints what it is looking at; attached and
 * full height, one `draw` produces the lot. Tested at 800x14701, ink to the
 * last row.
 *
 * The cost of that is memory, and it is the reason for [MAX_RENDER_PIXELS]:
 * the page is rasterized whole, so a document can be too long to render here
 * at all. What will not fit is cut and reported rather than quietly dropped.
 *
 * What it costs for the PDF. A PDF canvas records drawing operations rather
 * than pixels, so the text ought to stay text - but WebView does not draw
 * through it that way. A rendered file was opened and checked: image
 * XObjects, and no font objects at all, because Chromium composites to a
 * bitmap and hands that over. So each page is a picture of the page: not
 * selectable, not searchable, and bigger than the same page from the Windows
 * shell, which goes through WebView2's own print-to-PDF and gets real text.
 * Pagination is by height alone, so a line straddling a boundary is cut by it
 * rather than moved down, and headers and footers in the margins are not
 * possible. All of that is reported to the person rather than left to be
 * discovered.
 *
 * Everything counts in CSS pixels, which is the document's own unit, and
 * converts to device pixels only where something is actually rasterized.
 */
object Printing {

    private const val LOAD_TIMEOUT_SECONDS = 45L
    private const val MAIN_CALL_TIMEOUT_SECONDS = 60L

    /** How long to let the renderer paint after it is given its full size. */
    private const val PAINT_SETTLE_MS = 450L

    /** Pages past this are dropped rather than drawn, and said to be. */
    private const val MAX_PDF_PAGES = 500

    /**
     * The most device pixels the page may be laid out across.
     *
     * The whole document is rasterized at once, so this is a real ceiling on
     * how long a page can be rendered here, not a buffer size. Eighty million
     * is a little under what was tested working (800 CSS pixels across and
     * 14701 down, which is 2100x38590 device pixels on a 2.625 screen).
     */
    private const val MAX_RENDER_PIXELS = 80_000_000L

    /**
     * The most pixels one image may hold.
     *
     * A bitmap is flat memory - sixteen million pixels is sixty-four
     * megabytes of it - and the whole thing has to exist at once to be
     * encoded. At a thousand pixels across that still leaves a sixteen
     * thousand pixel drop, which is a long article.
     */
    private const val MAX_IMAGE_PIXELS = 16_000_000L

    private const val TAG = "KitboxPrinting"

    /** CSS pixels are 1/96in, and print attributes speak mils, 1/1000in. */
    private fun milsToCss(mils: Int): Int = (mils * 96.0 / 1000.0).roundToInt().coerceAtLeast(1)

    /**
     * Render [html] or [url] to a PDF, one file per page.
     *
     * Returns the *directory* those files are in - `page-0.pdf` upwards -
     * then `key=value` lines: `pages`, how many were written, and `wanted`,
     * how many the document needed. Those differ when it ran past
     * [MAX_PDF_PAGES] or [MAX_RENDER_PIXELS]. The caller stitches the pages
     * together, because `mt-core` already merges PDFs and is tested at it.
     *
     * One file per page because a `PdfDocument` holds every bitmap it is
     * given **by reference** until `writeTo`, and serializes them all at the
     * end. Reusing one page-sized bitmap therefore gave every page the last
     * band drawn - two pages that both showed the second half of the
     * document. Giving each page its own bitmap instead would hold the whole
     * document in memory twice over. So each page is written and closed while
     * its one bitmap is still alive, and the bitmap is reused for the next.
     *
     * Call this off the main thread: it blocks while the page loads and is
     * drawn, and both of those happen on the main thread.
     */
    @JvmStatic
    fun toPdf(
        context: Context,
        html: String?,
        url: String?,
        widthMils: Int,
        heightMils: Int,
        marginMils: Int,
        landscape: Boolean,
        backgrounds: Boolean,
        scalePercent: Int,
        settleMs: Long,
    ): String {
        // Worked out before the WebView exists, because the page has to be
        // laid out at this width from the first paint.
        val density = densityOf(context)
        val acrossMils = if (landscape) heightMils else widthMils
        val downMils = if (landscape) widthMils else heightMils
        val acrossCss = milsToCss(acrossMils - 2 * marginMils)
        val perPageCss = milsToCss(downMils - 2 * marginMils)
        val renderWidth = (acrossCss * density).toInt().coerceAtLeast(1)
        val perPage = (perPageCss * density).toInt().coerceAtLeast(1)

        val media = PrintAttributes.MediaSize("kitbox", "Page", widthMils, heightMils)
        val attributes = PrintAttributes.Builder()
            .setMediaSize(if (landscape) media.asLandscape() else media.asPortrait())
            .setMinMargins(PrintAttributes.Margins(marginMils, marginMils, marginMils, marginMils))
            .setResolution(PrintAttributes.Resolution("kitbox", "600dpi", 600, 600))
            .setColorMode(PrintAttributes.COLOR_MODE_COLOR)
            .build()

        val into = File(context.cacheDir, "render-" + System.nanoTime())
        if (!into.mkdirs() && !into.isDirectory) {
            throw IllegalStateException("nowhere to write the pages")
        }

        val counts = withPage(
            context, html, url, acrossCss, perPageCss, backgrounds, scalePercent, settleMs,
        ) { page ->
            val wanted = ceil(page.totalCss.toDouble() / perPageCss).toInt().coerceAtLeast(1)
            val pages = min(
                ceil(page.drawnCss.toDouble() / perPageCss).toInt().coerceAtLeast(1),
                MAX_PDF_PAGES,
            )

            // One page at a time, through a bitmap.
            //
            // The bitmap is not an optimisation, it is the only way a page
            // gets its own content: drawing the view straight onto a PDF
            // page's canvas with a clip looks right and is not, since a clip
            // limits what shows while the canvas still records every
            // operation, so each page ended up carrying a picture of the
            // whole document - seven pages of a 1881x16618 bitmap, in a
            // 643 KB file. Painting into a page-sized bitmap first keeps each
            // page to its own band, and the memory to one band.
            val strip = Bitmap.createBitmap(renderWidth, perPage, Bitmap.Config.ARGB_8888)
            val onto = Canvas(strip)
            val paint = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
            try {
                for (index in 0 until pages) {
                    strip.eraseColor(Color.WHITE)
                    onto.save()
                    // The view holds the whole document, so a page is a
                    // window onto it rather than something to go and fetch.
                    onto.translate(0f, -(index.toLong() * perPage).toFloat())
                    page.paint(onto)
                    onto.restore()
                    Log.i(
                        TAG,
                        "page " + (index + 1) + " of " + pages +
                            ", ink on " + inkedRows(strip) + " rows",
                    )

                    val doc = PrintedPdfDocument(context, attributes)
                    try {
                        val sheet = doc.startPage(0)
                        sheet.canvas.drawBitmap(strip, null, doc.pageContentRect, paint)
                        doc.finishPage(sheet)
                        FileOutputStream(File(into, "page-" + index + ".pdf")).use {
                            doc.writeTo(it)
                        }
                    } finally {
                        try {
                            doc.close()
                        } catch (_: Throwable) {
                        }
                    }
                }
            } finally {
                strip.recycle()
            }
            "pages=" + pages + "\nwanted=" + wanted
        }

        return into.absolutePath + "\n" + counts
    }

    /**
     * Render [html] or [url] to one image, and return where it was written.
     *
     * [widthCss] is CSS pixels across, and is also the width of the finished
     * image: the page is laid out at [widthCss] times the screen's density
     * and then drawn down to size, so its text is sampled from a sharper
     * render rather than drawn at final size. [viewportCss] is the height the
     * page believes the screen is - which decides what a full-height banner
     * fills - and the height of the image when [fullPage] is false.
     *
     * After the path come `key=value` lines: `width` and `height`, the
     * image's own size, and `full`, how tall the whole page was. The last two
     * differ when the drop ran past [MAX_IMAGE_PIXELS] or [MAX_RENDER_PIXELS].
     *
     * Call this off the main thread, for the same reason as [toPdf].
     */
    @JvmStatic
    fun toImage(
        context: Context,
        html: String?,
        url: String?,
        widthCss: Int,
        fullPage: Boolean,
        viewportCss: Int,
        backgrounds: Boolean,
        scalePercent: Int,
        settleMs: Long,
        format: String,
        quality: Int,
    ): String {
        val density = densityOf(context)
        val across = widthCss.coerceIn(80, 4000)
        val down = viewportCss.coerceIn(80, 20_000)

        val jpeg = format.equals("jpeg", true) || format.equals("jpg", true)
        val suffix = if (jpeg) ".jpg" else ".png"
        val out = File(context.cacheDir, "shot-" + System.nanoTime() + suffix)

        val sizes = withPage(
            context, html, url, across, down, backgrounds, scalePercent, settleMs,
            // Only the first screenful was asked for, so there is no reason
            // to rasterize the rest of the document.
            growToFit = fullPage,
        ) { page ->
            val ceiling = max(1L, MAX_IMAGE_PIXELS / across).toInt()
            val heightCss =
                (if (fullPage) page.drawnCss else down).coerceAtMost(ceiling).coerceAtLeast(1)

            val shot = Bitmap.createBitmap(across, heightCss, Bitmap.Config.ARGB_8888)
            try {
                // White first, always. A page is transparent wherever it sets
                // no background of its own, and JPEG has no alpha channel to
                // keep that in - it would come out black.
                shot.eraseColor(Color.WHITE)
                val onto = Canvas(shot)
                // Down into the view's device pixels. That scale is also what
                // samples the sharper render to size.
                onto.scale(1f / density, 1f / density)
                page.paint(onto)

                Log.i(
                    TAG,
                    "image " + across + "x" + heightCss + " of " + page.totalCss +
                        ", ink on " + inkedRows(shot) + " rows",
                )

                val kind = if (jpeg) Bitmap.CompressFormat.JPEG else Bitmap.CompressFormat.PNG
                FileOutputStream(out).use { file ->
                    if (!shot.compress(kind, quality.coerceIn(1, 100), file)) {
                        throw IllegalStateException("the image could not be encoded")
                    }
                }
            } finally {
                shot.recycle()
            }
            "width=" + across + "\nheight=" + heightCss + "\nfull=" + page.totalCss
        }

        if (!out.exists() || out.length() == 0L) {
            throw IllegalStateException("the renderer produced an empty file")
        }
        return out.absolutePath + "\n" + sizes
    }

    /**
     * A loaded page, laid out and painted, waiting to be drawn.
     *
     * [paint] posts to the main thread and waits, so the caller must be on
     * another one - which it is, because both entry points insist on that.
     */
    private class Loaded(
        private val main: Handler,
        private val view: WebView,
        /** The whole document's height, in CSS pixels. */
        val totalCss: Int,
        /** How much of it the view was actually given, in CSS pixels. */
        val drawnCss: Int,
    ) {
        /** Draw everything the view holds onto [canvas], at device scale. */
        fun paint(canvas: Canvas) {
            onMain(main, "drawing the page") { view.draw(canvas) }
        }
    }

    /**
     * Load a page, give it the room it asked for, and hand it to [use].
     *
     * [use] runs on the calling thread and may block; the view it is given is
     * only touched through [Loaded], which posts to the main thread.
     *
     * With [growToFit] the view is laid out again at the document's full
     * height once that is known, which is what makes a whole-page render
     * possible; without it the view stays [firstHeightCss] tall and only that
     * much of the page is ever painted.
     */
    private fun <T> withPage(
        context: Context,
        html: String?,
        url: String?,
        widthCss: Int,
        firstHeightCss: Int,
        backgrounds: Boolean,
        scalePercent: Int,
        settleMs: Long,
        growToFit: Boolean = true,
        use: (Loaded) -> T,
    ): T {
        check(Looper.myLooper() != Looper.getMainLooper()) {
            "rendering a page blocks, so it cannot run on the main thread"
        }

        val main = Handler(Looper.getMainLooper())
        val density = densityOf(context)
        val layoutWidth = (widthCss * density).toInt().coerceAtLeast(1)
        val loaded = CountDownLatch(1)
        val failure = AtomicReference<String?>(null)
        val held = AtomicReference<WebView?>(null)

        main.post {
            try {
                val view = WebView(context)
                held.set(view)
                view.settings.javaScriptEnabled = true
                view.settings.loadWithOverviewMode = false
                view.settings.useWideViewPort = false
                if (scalePercent in 10..200 && scalePercent != 100) {
                    @Suppress("DEPRECATION")
                    view.setInitialScale(scalePercent)
                }

                view.webViewClient = object : WebViewClient() {
                    override fun onPageFinished(v: WebView, finishedUrl: String) {
                        // Background colours are a CSS decision rather than a
                        // print setting: a page drops them unless it asks.
                        val css = if (backgrounds) {
                            "html,body{-webkit-print-color-adjust:exact;print-color-adjust:exact}"
                        } else {
                            "html,body{background:#fff !important}"
                        }
                        v.evaluateJavascript(
                            "(function(){var s=document.createElement('style');" +
                                "s.textContent=" + quoteForJs(css) + ";" +
                                "(document.head||document.documentElement).appendChild(s);})()",
                            null,
                        )
                        // Fonts and late scripts settle after the load event.
                        main.postDelayed({ loaded.countDown() }, settleMs.coerceIn(0, 10_000))
                    }

                    override fun onReceivedError(
                        v: WebView,
                        request: WebResourceRequest,
                        error: WebResourceError,
                    ) {
                        // Only the main document failing is fatal; a missing
                        // image is the page's own problem and still draws.
                        if (request.isForMainFrame) {
                            failure.compareAndSet(null, describe(error))
                            loaded.countDown()
                        }
                    }
                }

                // Into the window, behind everything the person can see.
                //
                // This is not a nicety; the file's own comment says what
                // happens without it. Index 0 puts the view under Tauri's
                // opaque WebView, so none of it reaches the screen, and
                // `cleanUp` takes it out again. Where there is no activity -
                // a share that started the process, say - it is laid out by
                // hand instead and only the first screenful can be had.
                val host = MainActivity.get()?.findViewById<ViewGroup>(android.R.id.content)
                if (host != null) {
                    host.addView(
                        view,
                        0,
                        FrameLayout.LayoutParams(layoutWidth, (firstHeightCss * density).toInt()),
                    )
                } else {
                    Log.w(TAG, "no window to render in; only the first screenful will draw")
                }
                layOut(view, layoutWidth, (firstHeightCss * density).toInt().coerceAtLeast(1))

                when {
                    url != null -> view.loadUrl(url)
                    html != null -> view.loadDataWithBaseURL(null, html, "text/html", "UTF-8", null)
                    else -> {
                        failure.compareAndSet(null, "nothing was given to render")
                        loaded.countDown()
                    }
                }
            } catch (e: Throwable) {
                failure.compareAndSet(null, e.message ?: e.toString())
                loaded.countDown()
            }
        }

        try {
            if (!loaded.await(LOAD_TIMEOUT_SECONDS, TimeUnit.SECONDS)) {
                throw IllegalStateException(
                    "the page did not finish loading in " + LOAD_TIMEOUT_SECONDS + "s",
                )
            }
            failure.get()?.let { throw IllegalStateException(it) }
            val view = held.get() ?: throw IllegalStateException("the renderer went away")

            // The page's own idea of its height, in CSS pixels.
            val total = onMain(main, "measuring the page") {
                @Suppress("DEPRECATION")
                val reported = (view.contentHeight * view.scale / density).toInt()
                max(max(reported, firstHeightCss), 1)
            }

            // What will fit. The whole document is rasterized at once, so a
            // long enough page cannot be rendered whole at all, and the
            // honest answer is to render what fits and say how much that was.
            val ceilingCss =
                (MAX_RENDER_PIXELS / (layoutWidth * density.toDouble())).toInt().coerceAtLeast(1)
            val drawn = if (growToFit) min(total, ceilingCss) else firstHeightCss
            if (growToFit && drawn < total) {
                Log.w(TAG, "the page is " + total + " css px and only " + drawn + " will fit")
            }

            onMain(main, "giving the page its height") {
                val tall = (drawn * density).toInt().coerceAtLeast(1)
                view.layoutParams?.let { it.height = tall; view.layoutParams = it }
                layOut(view, layoutWidth, tall)
                view.invalidate()
            }
            Thread.sleep(PAINT_SETTLE_MS)
            Log.i(TAG, "the page is " + total + " css px tall, rendering " + drawn)

            return use(Loaded(main, view, total, drawn))
        } finally {
            cleanUp(main, held.get())
        }
    }

    /**
     * Run [block] on the main thread and wait for its answer.
     *
     * Waiting is the point: a WebView may only be touched from the thread it
     * was made on, and this is a sequence of touches whose order matters.
     */
    private fun <T> onMain(main: Handler, what: String, block: () -> T): T {
        val done = CountDownLatch(1)
        val value = AtomicReference<Any?>(null)
        val failed = AtomicReference<Throwable?>(null)
        main.post {
            try {
                value.set(block())
            } catch (e: Throwable) {
                failed.set(e)
            } finally {
                done.countDown()
            }
        }
        if (!done.await(MAIN_CALL_TIMEOUT_SECONDS, TimeUnit.SECONDS)) {
            throw IllegalStateException(
                what + " did not finish in " + MAIN_CALL_TIMEOUT_SECONDS + "s",
            )
        }
        failed.get()?.let { throw it }
        @Suppress("UNCHECKED_CAST")
        return value.get() as T
    }

    /**
     * How many sampled rows of [bitmap] hold anything but white.
     *
     * For the log, and only for the log. The whole point of this file's
     * history is that a byte count cannot tell a blank page from a full one,
     * and right after drawing it is the cheapest place to notice.
     */
    private fun inkedRows(bitmap: Bitmap): Int {
        val step = max(1, bitmap.height / 60)
        val across = max(1, bitmap.width / 40)
        var rows = 0
        var y = 0
        while (y < bitmap.height) {
            var x = 0
            while (x < bitmap.width) {
                val c = bitmap.getPixel(x, y)
                if (Color.red(c) < 220 || Color.green(c) < 220 || Color.blue(c) < 220) {
                    rows++
                    break
                }
                x += across
            }
            y += step
        }
        return rows
    }

    /** Measure and place a view, in case nothing else is going to. */
    private fun layOut(view: View, width: Int, height: Int) {
        view.measure(
            View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(height, View.MeasureSpec.EXACTLY),
        )
        view.layout(0, 0, width, height)
    }

    /** The screen's density, never below 1, which is also the oversampling. */
    private fun densityOf(context: Context): Float =
        context.resources.displayMetrics.density.coerceAtLeast(1f)

    /** Take the WebView out of the window and destroy it, on the main thread. */
    private fun cleanUp(main: Handler, web: WebView?) {
        if (web == null) return
        val done = CountDownLatch(1)
        main.post {
            try {
                web.stopLoading()
                (web.parent as? ViewGroup)?.removeView(web)
                web.destroy()
            } catch (_: Throwable) {
            } finally {
                done.countDown()
            }
        }
        done.await(5, TimeUnit.SECONDS)
    }

    private fun describe(error: WebResourceError): String =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            "the page could not be loaded: " + error.description
        } else {
            "the page could not be loaded"
        }

    /** A JavaScript string literal, so a stylesheet cannot end the statement. */
    private fun quoteForJs(text: String): String {
        val b = StringBuilder("\"")
        for (c in text) {
            when (c) {
                '\\' -> b.append("\\\\")
                '"' -> b.append("\\\"")
                '\n' -> b.append("\\n")
                '\r' -> b.append("\\r")
                else -> b.append(c)
            }
        }
        return b.append('"').toString()
    }
}
