package com.kitbox.android

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.print.PrintAttributes
import android.print.pdf.PrintedPdfDocument
import android.view.View
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.ceil

/**
 * Lay out a web page and draw it into a PDF.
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
 * So the page is drawn rather than printed: the WebView is laid out at the
 * width of the paper and painted onto the canvas of each `PrintedPdfDocument`
 * page.
 *
 * What that costs, and it is not small. The first version of this comment
 * claimed the text stayed text, because a PDF canvas records drawing
 * operations rather than pixels. It does - but WebView does not draw through
 * it that way. The finished file was checked and it holds seven image
 * XObjects and no font objects at all: Chromium composites to a bitmap and
 * hands that over. So each page is a picture of the page. It is not
 * selectable, not searchable, and bigger than the same page from the Windows
 * shell, which goes through WebView2's own print-to-PDF and gets real text.
 *
 * Pagination is by height alone, too: a line that straddles a page boundary
 * is cut by it rather than pushed down. And headers and footers in the
 * margins are not possible.
 *
 * All three are reported to the person rather than left to be discovered.
 */
object Printing {

    private const val LOAD_TIMEOUT_SECONDS = 45L
    private const val DRAW_TIMEOUT_SECONDS = 60L

    /**
     * Render [html] or [url] to a PDF and return the file it was written to.
     *
     * Call this off the main thread: it blocks while the page loads and is
     * drawn, and both happen on the main thread.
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
        check(Looper.myLooper() != Looper.getMainLooper()) {
            "Printing.toPdf blocks, so it cannot run on the main thread"
        }

        val main = Handler(Looper.getMainLooper())
        val out = File(context.cacheDir, "render-${System.nanoTime()}.pdf")
        val loaded = CountDownLatch(1)
        val drawn = CountDownLatch(1)
        val failure = AtomicReference<String?>(null)
        val held = AtomicReference<WebView?>(null)

        // Worked out before the WebView exists, because the page has to be
        // laid out at this width from the first paint. Points are 1/72in and
        // CSS pixels 1/96in; device pixels are CSS pixels times the screen's
        // density, which also supplies the oversampling.
        val acrossMils = if (landscape) heightMils else widthMils
        val contentPts = (acrossMils - 2 * marginMils) * 72.0 / 1000.0
        val density = context.resources.displayMetrics.density.coerceAtLeast(1f)
        val renderWidth = (contentPts * 96.0 / 72.0 * density).toInt().coerceAtLeast(1)
        val downMils = if (landscape) widthMils else heightMils
        val contentDownPts = (downMils - 2 * marginMils) * 72.0 / 1000.0
        val perPage = (contentDownPts * 96.0 / 72.0 * density).toInt().coerceAtLeast(1)

        val media = PrintAttributes.MediaSize("kitbox", "Page", widthMils, heightMils)
        val attributes = PrintAttributes.Builder()
            .setMediaSize(if (landscape) media.asLandscape() else media.asPortrait())
            .setMinMargins(PrintAttributes.Margins(marginMils, marginMils, marginMils, marginMils))
            .setResolution(PrintAttributes.Resolution("kitbox", "600dpi", 600, 600))
            .setColorMode(PrintAttributes.COLOR_MODE_COLOR)
            .build()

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
                                "s.textContent=${quoteForJs(css)};" +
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

                // Measured and laid out by hand, rather than attached to
                // the window first.
                //
                // Attaching was the original plan, and it quietly did nothing:
                // the context Tauri hands this code is not an Activity, so
                // there was no decor view to add to and the WebView was never
                // attached at all. An unattached view is zero wide, Chromium
                // falls back to a viewport about a hundred CSS pixels across,
                // and the document comes out as a narrow column running to
                // three times the pages. Laying it out explicitly needs no
                // window, no Activity, and nothing on screen.
                view.measure(
                    View.MeasureSpec.makeMeasureSpec(renderWidth, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(perPage, View.MeasureSpec.EXACTLY),
                )
                view.layout(0, 0, renderWidth, perPage)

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

        if (!loaded.await(LOAD_TIMEOUT_SECONDS, TimeUnit.SECONDS)) {
            cleanUp(main, held.get())
            throw IllegalStateException("the page did not finish loading in ${LOAD_TIMEOUT_SECONDS}s")
        }
        failure.get()?.let {
            cleanUp(main, held.get())
            throw IllegalStateException(it)
        }

        main.post {
            var document: PrintedPdfDocument? = null
            try {
                val view = held.get() ?: throw IllegalStateException("the renderer went away")
                val doc = PrintedPdfDocument(context, attributes)
                document = doc
                val content: Rect = doc.pageContentRect

                // The page was laid out at `renderWidth` when it loaded, so
                // its own reported height is the one to trust here.
                @Suppress("DEPRECATION")
                val fromContent = (view.contentHeight * view.scale).toInt()
                val totalHeight = maxOf(fromContent, view.height, 1)
                view.measure(
                    View.MeasureSpec.makeMeasureSpec(renderWidth, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(totalHeight, View.MeasureSpec.EXACTLY),
                )
                view.layout(0, 0, renderWidth, totalHeight)
                val factorBack = renderWidth.toFloat() / content.width()
                val pages = ceil(totalHeight.toDouble() / perPage).toInt().coerceIn(1, 500)

                // One strip at a time, through a bitmap.
                //
                // Drawing the view straight onto the page canvas with a clip
                // looks right and is not: a clip limits what shows, while the
                // canvas still records every operation, so each page ended up
                // carrying a picture of the whole document. Seven pages of a
                // 1881x16618 bitmap, in a 643 KB file. Painting into a
                // page-sized bitmap first keeps each page to its own strip,
                // and keeps the memory to one strip rather than all of them.
                val strip = Bitmap.createBitmap(renderWidth, perPage, Bitmap.Config.ARGB_8888)
                val into = Canvas(strip)
                val paint = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
                val target = Rect(content.left, content.top, content.right, content.bottom)
                try {
                    for (index in 0 until pages) {
                        strip.eraseColor(android.graphics.Color.WHITE)
                        into.save()
                        into.translate(0f, -(index.toLong() * perPage).toFloat())
                        view.draw(into)
                        into.restore()

                        val page = doc.startPage(index)
                        page.canvas.drawBitmap(strip, null, target, paint)
                        doc.finishPage(page)
                    }
                } finally {
                    strip.recycle()
                }

                FileOutputStream(out).use { doc.writeTo(it) }
            } catch (e: Throwable) {
                failure.compareAndSet(null, e.message ?: e.toString())
            } finally {
                try { document?.close() } catch (_: Throwable) {}
                drawn.countDown()
            }
        }

        val finished = drawn.await(DRAW_TIMEOUT_SECONDS, TimeUnit.SECONDS)
        cleanUp(main, held.get())

        if (!finished) throw IllegalStateException("rendering did not finish in ${DRAW_TIMEOUT_SECONDS}s")
        failure.get()?.let { throw IllegalStateException(it) }
        if (!out.exists() || out.length() == 0L) {
            throw IllegalStateException("the renderer produced an empty file")
        }
        return out.absolutePath
    }

    /** Take the WebView off the window and destroy it, on the main thread. */
    private fun cleanUp(main: Handler, web: WebView?) {
        if (web == null) return
        val done = CountDownLatch(1)
        main.post {
            try {
                web.stopLoading()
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
            "the page could not be loaded: ${error.description}"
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
