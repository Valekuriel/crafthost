package com.crafthost.android

import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.graphics.Typeface
import android.net.Uri
import android.net.http.SslError
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.text.TextUtils
import android.util.Base64
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.InputMethodManager
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.SslErrorHandler
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

class MainActivity : Activity() {
    private lateinit var webView: WebView
    private lateinit var offlineView: View
    private lateinit var offlineDetail: TextView
    private lateinit var progressBar: ProgressBar
    private lateinit var addressLabel: TextView
    private lateinit var noticeBar: TextView

    private var currentUrl: String = ""
    private var fileCallback: ValueCallback<Array<Uri>>? = null
    private val downloads = ConcurrentHashMap<String, DownloadSink>()
    private val handler = Handler(Looper.getMainLooper())
    private val hideNotice = Runnable { noticeBar.visibility = View.GONE }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(buildLayout())

        configureWebView()

        val saved = ServerUrl.normalize(
            getSharedPreferences(ServerUrl.PREFS, Context.MODE_PRIVATE)
                .getString(ServerUrl.KEY_URL, ServerUrl.DEFAULT) ?: ServerUrl.DEFAULT,
        ) ?: ServerUrl.DEFAULT
        loadServer(saved)
    }

    private fun buildLayout(): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(chColor(R.color.ch_bg))
        }

        val toolbar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(chColor(R.color.ch_bg))
            setPadding(dp(14), dp(6), dp(8), dp(6))
            minimumHeight = dp(56)
        }
        val mark = TextView(this).apply {
            text = "C"
            textSize = 18f
            gravity = Gravity.CENTER
            setTextColor(chColor(R.color.ch_on_accent))
            typeface = Typeface.create("sans-serif", Typeface.BOLD)
            background = outlinedBackground(
                chColor(R.color.ch_accent),
                chColor(R.color.ch_accent),
                radiusDp = 2,
            )
        }
        toolbar.addView(mark, LinearLayout.LayoutParams(dp(32), dp(32)))

        val titles = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        titles.addView(labelText("Crafthost", 18f, R.color.ch_strong, bold = true))
        addressLabel = labelText("", 11f, R.color.ch_muted).apply {
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.MIDDLE
        }
        titles.addView(addressLabel)
        toolbar.addView(titles, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
            marginStart = dp(10)
        })

        val settings = Button(this).apply {
            text = "Settings"
            setOnClickListener {
                startActivity(Intent(this@MainActivity, SettingsActivity::class.java))
            }
        }
        styleButton(settings, primary = false, compact = true)
        toolbar.addView(settings, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(44)).apply {
            marginStart = dp(6)
        })
        root.addView(toolbar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        root.addView(View(this).apply { setBackgroundColor(chColor(R.color.ch_line)) }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1)))

        noticeBar = TextView(this).apply {
            visibility = View.GONE
            setBackgroundColor(chColor(R.color.ch_accent_dim))
            setTextColor(chColor(R.color.ch_accent))
            textSize = 12.5f
            setPadding(dp(14), dp(8), dp(14), dp(8))
            setOnClickListener { visibility = View.GONE }
        }
        root.addView(noticeBar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = true
            progressTintList = android.content.res.ColorStateList.valueOf(chColor(R.color.ch_accent))
            visibility = View.GONE
        }
        root.addView(progressBar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(3)))

        val content = FrameLayout(this)
        webView = WebView(this)
        content.addView(webView, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        ))

        offlineView = buildOfflineView()
        offlineView.visibility = View.GONE
        content.addView(offlineView, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        ))
        root.addView(content, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        return root
    }

    private fun buildOfflineView(): View {
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(chColor(R.color.ch_bg))
            setPadding(dp(22), dp(28), dp(22), dp(28))
        }
        column.addView(labelText("OFFLINE", 11f, R.color.ch_accent, bold = true).apply {
            letterSpacing = 0.12f
        })
        column.addView(labelText("Cannot reach the Crafthost panel", 22f, R.color.ch_strong, bold = true).apply {
            setLineSpacing(0f, 1.08f)
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(6)
        })

        offlineDetail = labelText("", 13.5f, R.color.ch_text).apply {
            setLineSpacing(0f, 1.25f)
        }
        column.addView(offlineDetail, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(12)
        })

        val startHint = labelText(
            "Start the panel on your PC first:\n\ncargo run --bin crafthost-panel -- --port 8443\n\nThen tap Retry. The emulator reaches your PC at 10.0.2.2.",
            12.5f,
            R.color.ch_muted,
        ).apply {
            setLineSpacing(0f, 1.2f)
            setTextIsSelectable(true)
        }
        column.addView(startHint, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(14)
        })

        val retry = Button(this).apply {
            text = "Retry"
            setOnClickListener { loadServer(currentUrl) }
        }
        styleButton(retry, primary = true)
        column.addView(retry, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(20)
        })

        val settings = Button(this).apply {
            text = "Change server address"
            setOnClickListener {
                startActivity(Intent(this@MainActivity, SettingsActivity::class.java))
            }
        }
        styleButton(settings, primary = false)
        column.addView(settings, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(10)
        })

        return ScrollView(this).apply {
            isFillViewport = true
            addView(column)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun configureWebView() {
        val settings = webView.settings
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.databaseEnabled = true
        settings.loadsImagesAutomatically = true
        settings.useWideViewPort = true
        settings.loadWithOverviewMode = true
        settings.builtInZoomControls = false
        settings.displayZoomControls = false
        settings.setSupportZoom(true)
        settings.allowFileAccess = false
        settings.allowContentAccess = true
        settings.mediaPlaybackRequiresUserGesture = true
        settings.setGeolocationEnabled(false)
        settings.safeBrowsingEnabled = false
        settings.userAgentString = settings.userAgentString + " CrafthostAndroid/0.3.9-test"

        webView.setBackgroundColor(chColor(R.color.ch_bg))
        webView.isFocusable = true
        webView.isFocusableInTouchMode = true
        webView.descendantFocusability = ViewGroup.FOCUS_AFTER_DESCENDANTS

        val cookies = CookieManager.getInstance()
        cookies.setAcceptCookie(true)
        cookies.setAcceptThirdPartyCookies(webView, false)

        webView.addJavascriptInterface(Bridge(), "CrafthostAndroid")

        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val uri = request.url
                if (!isAllowed(uri)) {
                    showNotice("Blocked: ${uri.host ?: uri.scheme ?: "unknown"} is not the configured panel address.")
                    return true
                }
                return false
            }

            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                val uri = request.url
                val scheme = uri.scheme?.lowercase()
                if (scheme == "http" || scheme == "https") {
                    if (!isAllowed(uri)) {
                        return WebResourceResponse(
                            "text/plain",
                            "utf-8",
                            403,
                            "Blocked",
                            mapOf("Cache-Control" to "no-store"),
                            ByteArrayInputStream(ByteArray(0)),
                        )
                    }
                }
                return null
            }

            override fun onPageStarted(view: WebView, url: String?, favicon: android.graphics.Bitmap?) {
                super.onPageStarted(view, url, favicon)
                progressBar.visibility = View.VISIBLE
            }

            override fun onPageFinished(view: WebView, url: String?) {
                super.onPageFinished(view, url)
                progressBar.visibility = View.GONE
                if (!url.isNullOrBlank() && url != "about:blank") {
                    offlineView.visibility = View.GONE
                    webView.requestFocus()
                }
            }

            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                super.onReceivedError(view, request, error)
                if (request.isForMainFrame) {
                    showOffline("The panel did not answer (${error.description ?: "network error"}).")
                }
            }

            override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
                val host = Uri.parse(error.url).host
                if (host != null && LocalHosts.isLocalHost(host) && isAllowed(Uri.parse(error.url))) {
                    handler.proceed()
                } else {
                    handler.cancel()
                    showOffline("The certificate for ${host ?: "this address"} is not trusted. Crafthost only accepts local self-signed certificates.")
                }
            }
        }

        webView.webChromeClient = object : WebChromeClient() {
            override fun onProgressChanged(view: WebView?, newProgress: Int) {
                super.onProgressChanged(view, newProgress)
                progressBar.progress = newProgress
                if (newProgress >= 100 && offlineView.visibility != View.VISIBLE) {
                    progressBar.visibility = View.GONE
                }
            }

            override fun onShowFileChooser(
                webView: WebView?,
                filePathCallback: ValueCallback<Array<Uri>>?,
                fileChooserParams: FileChooserParams?,
            ): Boolean {
                fileCallback?.onReceiveValue(null)
                fileCallback = filePathCallback
                val intent = try {
                    fileChooserParams?.createIntent() ?: Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                    }
                } catch (_: Exception) {
                    Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                    }
                }
                if (intent.resolveActivity(packageManager) == null) {
                    fileCallback = null
                    filePathCallback?.onReceiveValue(null)
                    showNotice("No file picker is available.")
                    return false
                }
                return try {
                    @Suppress("DEPRECATION")
                    startActivityForResult(intent, REQUEST_FILE)
                    true
                } catch (_: ActivityNotFoundException) {
                    fileCallback = null
                    filePathCallback?.onReceiveValue(null)
                    showNotice("No file picker is available.")
                    false
                }
            }
        }

        webView.setDownloadListener { url, _, contentDisposition, mimeType, _ ->
            handleDownload(url, contentDisposition, mimeType)
        }
    }

    private fun isAllowed(uri: Uri): Boolean {
        val server = Uri.parse(currentUrl)
        val scheme = uri.scheme?.lowercase() ?: return false
        if (scheme != "http" && scheme != "https") return false
        val serverScheme = server.scheme?.lowercase() ?: return false
        if (scheme != serverScheme) return false
        val host = uri.host?.lowercase() ?: return false
        val serverHost = server.host?.lowercase() ?: return false
        if (host != serverHost) return false
        return effectivePort(uri) == effectivePort(server)
    }

    private fun effectivePort(uri: Uri): Int {
        if (uri.port != -1) return uri.port
        return if (uri.scheme?.equals("https", true) == true) 443 else 80
    }

    private fun loadServer(url: String) {
        currentUrl = url
        addressLabel.text = ServerUrl.display(url)
        offlineView.visibility = View.GONE
        progressBar.visibility = View.VISIBLE
        webView.loadUrl(url)
    }

    private fun showOffline(detail: String) {
        progressBar.visibility = View.GONE
        offlineDetail.text = "$detail\n\nAddress: $currentUrl"
        offlineView.visibility = View.VISIBLE
    }

    private fun showNotice(message: String) {
        noticeBar.text = message
        noticeBar.visibility = View.VISIBLE
        handler.removeCallbacks(hideNotice)
        handler.postDelayed(hideNotice, 6500)
    }

    private fun handleDownload(url: String, contentDisposition: String?, mimeType: String?) {
        val scheme = Uri.parse(url).scheme?.lowercase()
        if (scheme == "http" || scheme == "https") {
            if (!isAllowed(Uri.parse(url))) {
                showNotice("Blocked download from another address.")
                return
            }
        } else if (scheme != "blob") {
            showNotice("Blocked download from another address.")
            return
        }
        val guessed = URLUtil.guessFileName(url, contentDisposition, mimeType)
        val name = if (guessed.isBlank() || guessed == "downloadfile.bin") "crafthost-download" else guessed
        val script = """
            (function () {
              var url = ${JSONObject.quote(url)};
              var name = ${JSONObject.quote(name)};
              fetch(url, { credentials: 'include' }).then(function (r) {
                if (!r.ok) throw new Error('HTTP ' + r.status);
                return r.blob();
              }).then(function (blob) {
                var id = CrafthostAndroid.beginDownload(name);
                if (!id) return;
                var reader = new FileReader();
                var offset = 0;
                var chunk = 256 * 1024;
                function next() {
                  if (offset >= blob.size) { CrafthostAndroid.finishDownload(id); return; }
                  var slice = blob.slice(offset, offset + chunk);
                  reader.onloadend = function () {
                    var s = String(reader.result || '');
                    var comma = s.indexOf(',');
                    CrafthostAndroid.appendDownload(id, comma >= 0 ? s.substring(comma + 1) : '');
                    offset += chunk;
                    next();
                  };
                  reader.onerror = function () { CrafthostAndroid.failDownload(id); };
                  reader.readAsDataURL(slice);
                }
                next();
              }).catch(function (error) {
                CrafthostAndroid.downloadFailed(String(error));
              });
            })();
        """.trimIndent()
        webView.evaluateJavascript(script, null)
    }

    private inner class Bridge {
        @JavascriptInterface
        fun beginDownload(name: String): String {
            return try {
                val sink = openDownloadSink(name)
                val id = UUID.randomUUID().toString()
                downloads[id] = sink
                id
            } catch (error: Exception) {
                runOnUiThread { showNotice("Download failed: ${error.message ?: "cannot write file"}") }
                ""
            }
        }

        @JavascriptInterface
        fun appendDownload(id: String, base64: String) {
            val sink = downloads[id] ?: return
            try {
                sink.write(Base64.decode(base64, Base64.DEFAULT))
            } catch (error: Exception) {
                failDownload(id)
            }
        }

        @JavascriptInterface
        fun finishDownload(id: String) {
            val sink = downloads.remove(id) ?: return
            try {
                sink.finish()
                runOnUiThread { showNotice("Saved ${sink.displayName} to Downloads.") }
            } catch (error: Exception) {
                sink.abort()
                runOnUiThread { showNotice("Download failed: ${error.message ?: "cannot save file"}") }
            }
        }

        @JavascriptInterface
        fun failDownload(id: String) {
            val sink = downloads.remove(id) ?: return
            sink.abort()
            runOnUiThread { showNotice("Download failed.") }
        }

        @JavascriptInterface
        fun downloadFailed(message: String) {
            runOnUiThread { showNotice("Download failed: $message") }
        }
    }

    private fun openDownloadSink(rawName: String): DownloadSink {
        val name = sanitizeFileName(rawName)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                put(MediaStore.MediaColumns.MIME_TYPE, "application/octet-stream")
                put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val uri = contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: throw IllegalStateException("Cannot create download entry")
            val stream = contentResolver.openOutputStream(uri)
                ?: throw IllegalStateException("Cannot open download entry")
            return DownloadSink(
                name,
                stream,
                onFinish = {
                    val done = ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }
                    contentResolver.update(uri, done, null, null)
                },
                onAbort = { contentResolver.delete(uri, null, null) },
            )
        }
        val dir = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: filesDir
        dir.mkdirs()
        var file = File(dir, name)
        if (file.exists()) {
            val base = name.substringBeforeLast('.', name)
            val ext = if (name.contains('.')) "." + name.substringAfterLast('.') else ""
            var index = 1
            while (file.exists()) {
                file = File(dir, "$base ($index)$ext")
                index += 1
            }
        }
        return DownloadSink(
            file.name,
            FileOutputStream(file),
            onFinish = {},
            onAbort = { file.delete() },
        )
    }

    private fun sanitizeFileName(rawName: String): String {
        var name = Uri.decode(rawName).substringAfterLast('/').substringAfterLast('\\')
        name = name.replace(Regex("[\\u0000-\\u001f<>:\"|?*]"), "_").trim('.')
        if (name.isEmpty()) name = "crafthost-download"
        if (name.length > 120) name = name.take(120)
        return name
    }

    private class DownloadSink(
        val displayName: String,
        private val stream: OutputStream,
        private val onFinish: () -> Unit,
        private val onAbort: () -> Unit,
    ) {
        private var closed = false

        @Synchronized
        fun write(bytes: ByteArray) {
            if (closed) return
            stream.write(bytes)
        }

        @Synchronized
        fun finish() {
            if (closed) return
            closed = true
            try {
                stream.flush()
                stream.close()
                onFinish()
            } catch (error: Exception) {
                try {
                    onAbort()
                } catch (_: Exception) {
                }
                throw error
            }
        }

        @Synchronized
        fun abort() {
            if (closed) return
            closed = true
            try {
                stream.close()
            } catch (_: Exception) {
            }
            try {
                onAbort()
            } catch (_: Exception) {
            }
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        if (this::webView.isInitialized && webView.canGoBack()) {
            webView.goBack()
            return
        }
        @Suppress("DEPRECATION")
        super.onBackPressed()
    }

    override fun onResume() {
        super.onResume()
        if (this::webView.isInitialized) webView.onResume()
        val saved = ServerUrl.normalize(
            getSharedPreferences(ServerUrl.PREFS, Context.MODE_PRIVATE)
                .getString(ServerUrl.KEY_URL, ServerUrl.DEFAULT) ?: ServerUrl.DEFAULT,
        ) ?: ServerUrl.DEFAULT
        if (saved != currentUrl) {
            loadServer(saved)
        }
    }

    override fun onPause() {
        CookieManager.getInstance().flush()
        if (this::webView.isInitialized) webView.onPause()
        super.onPause()
    }

    override fun onStop() {
        CookieManager.getInstance().flush()
        super.onStop()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_FILE) return
        val callback = fileCallback
        fileCallback = null
        var results: Array<Uri>? = null
        if (resultCode == RESULT_OK && data != null) {
            val clip = data.clipData
            results = when {
                clip != null -> Array(clip.itemCount) { clip.getItemAt(it).uri }
                data.data != null -> arrayOf(data.data!!)
                else -> null
            }
        }
        callback?.onReceiveValue(results)
        if (results != null && this::webView.isInitialized) {
            webView.requestFocus()
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.showSoftInput(webView, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    override fun onDestroy() {
        handler.removeCallbacks(hideNotice)
        downloads.values.forEach { it.abort() }
        downloads.clear()
        if (this::webView.isInitialized) {
            webView.removeJavascriptInterface("CrafthostAndroid")
            webView.destroy()
        }
        super.onDestroy()
    }

    companion object {
        private const val REQUEST_FILE = 4101
    }
}
