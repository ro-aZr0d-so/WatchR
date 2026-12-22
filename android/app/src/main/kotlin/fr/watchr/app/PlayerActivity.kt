package fr.watchr.app

import android.app.PictureInPictureParams
import android.content.Context
import android.content.res.Configuration
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Rational
import android.view.GestureDetector
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.WindowManager
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.ui.PlayerView
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

class PlayerActivity : AppCompatActivity() {
    companion object {
        const val EXTRA_URL = "watchr.url"
        const val EXTRA_TITLE = "watchr.title"
        const val EXTRA_START_MS = "watchr.start_ms"
        const val EXTRA_BUFFER_PROFILE = "watchr.buffer_profile"
        const val EXTRA_HEADERS_JSON = "watchr.headers_json"
        const val EXTRA_SUBTITLES_JSON = "watchr.subtitles_json"
        private const val POLL_INTERVAL_MS = 500L
        private val BLOCKED_HEADERS = setOf("host", "content-length", "transfer-encoding", "connection")
    }

    private external fun nativeOnPlayerState(
        positionSecs: Double,
        durationSecs: Double,
        bufferedSecs: Double,
        paused: Boolean,
        buffering: Boolean
    )

    private external fun nativeOnPlayerClosed()

    private var player: ExoPlayer? = null
    private lateinit var playerView: PlayerView
    private var reconnectPositionMs: Long? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    private val pollRunnable = object : Runnable {
        override fun run() {
            pushNativeState()
            if (!isFinishing && !isDestroyed) {
                mainHandler.postDelayed(this, POLL_INTERVAL_MS)
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            hide(WindowInsetsCompat.Type.systemBars())
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }

        playerView = PlayerView(this).apply {
            useController = true
            setShowBuffering(PlayerView.SHOW_BUFFERING_WHEN_PLAYING)
        }
        setContentView(playerView)

        val rawUrl = intent.getStringExtra(EXTRA_URL)?.trim() ?: return finish()
        val mediaUri = validateMediaUri(rawUrl) ?: return finish()
        val title = intent.getStringExtra(EXTRA_TITLE) ?: "WatchR"
        val startMs = intent.getLongExtra(EXTRA_START_MS, 0L).coerceAtLeast(0L)
        val bufferProfile = intent.getStringExtra(EXTRA_BUFFER_PROFILE) ?: "travel"
        val headersMap = parseHeaders(intent.getStringExtra(EXTRA_HEADERS_JSON))
        val subtitleConfigs = parseSubtitles(intent.getStringExtra(EXTRA_SUBTITLES_JSON))

        val (minBufMs, maxBufMs, targetBytes) = when (bufferProfile.lowercase()) {
            "eco" -> Triple(60_000, 180_000, 128 * 1024 * 1024)
            "normal" -> Triple(90_000, 240_000, 192 * 1024 * 1024)
            else -> Triple(120_000, 300_000, 256 * 1024 * 1024)
        }

        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(minBufMs, maxBufMs, 2_500, 5_000)
            .setBackBuffer(60_000, true)
            .setTargetBufferBytes(targetBytes)
            .setPrioritizeTimeOverSizeThresholds(false)
            .build()
        val dataSourceFactory = DefaultHttpDataSource.Factory()
            .setConnectTimeoutMs(30_000)
            .setReadTimeoutMs(30_000)
            .setAllowCrossProtocolRedirects(false)
            .apply {
                if (headersMap.isNotEmpty()) {
                    setDefaultRequestProperties(headersMap)
                }
            }
        val mediaSourceFactory = DefaultMediaSourceFactory(dataSourceFactory)
            .setLoadErrorHandlingPolicy(DefaultLoadErrorHandlingPolicy(6))

        val audioAttrs = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
            .build()

        val exo = ExoPlayer.Builder(this)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(mediaSourceFactory)
            .setAudioAttributes(audioAttrs, true)
            .setHandleAudioBecomingNoisy(true)
            .build().also { p ->
            val mediaItemBuilder = MediaItem.Builder()
                .setUri(mediaUri)
                .setMediaMetadata(MediaMetadata.Builder().setTitle(title).build())
            if (subtitleConfigs.isNotEmpty()) {
                mediaItemBuilder.setSubtitleConfigurations(subtitleConfigs)
            }
            val mediaItem = mediaItemBuilder.build()
            p.setMediaItem(mediaItem, startMs)
            p.addListener(object : Player.Listener {
                override fun onIsPlayingChanged(isPlaying: Boolean) {
                    if (isPlaying) {
                        reconnectPositionMs = null
                    }
                    pushNativeState()
                }

                override fun onPlaybackStateChanged(playbackState: Int) {
                    if (playbackState == Player.STATE_READY) {
                        reconnectPositionMs = null
                    }
                    pushNativeState()
                }

                override fun onPlayerError(error: PlaybackException) {
                    reconnectPositionMs = p.currentPosition.coerceAtLeast(0L)
                    pushNativeState()
                }
            })
            p.prepare()
            p.playWhenReady = true
        }
        player = exo
        playerView.player = exo
        attachTouchGestures()
        registerNetworkRecovery()
        mainHandler.postDelayed(pollRunnable, POLL_INTERVAL_MS)
    }

    private fun attachTouchGestures() {
        val audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        val maxVol = audioManager?.getStreamMaxVolume(AudioManager.STREAM_MUSIC)?.coerceAtLeast(1) ?: 1
        var brightness = window.attributes.screenBrightness.let { if (it in 0f..1f) it else 0.5f }
        var volumeAccum = (audioManager?.getStreamVolume(AudioManager.STREAM_MUSIC) ?: 0).toFloat()

        val detector = GestureDetector(
            this,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onDoubleTap(e: MotionEvent): Boolean {
                    val exo = player ?: return false
                    val delta = if (e.x < playerView.width / 2f) -10_000L else 10_000L
                    val dur = exo.duration.coerceAtLeast(0L)
                    val target = (exo.currentPosition + delta).coerceIn(0L, if (dur > 0L) dur else Long.MAX_VALUE)
                    exo.seekTo(target)
                    return true
                }

                override fun onScroll(
                    e1: MotionEvent?,
                    e2: MotionEvent,
                    distanceX: Float,
                    distanceY: Float
                ): Boolean {
                    if (e1 == null || playerView.height <= 0) return false
                    if (kotlin.math.abs(distanceY) <= kotlin.math.abs(distanceX)) return false
                    val ratio = distanceY / playerView.height.toFloat()
                    if (e1.x < playerView.width / 2f) {
                        brightness = (brightness + ratio * 1.4f).coerceIn(0.05f, 1.0f)
                        val lp = window.attributes
                        lp.screenBrightness = brightness
                        window.attributes = lp
                    } else if (audioManager != null) {
                        volumeAccum = (volumeAccum + ratio * maxVol * 1.4f).coerceIn(0f, maxVol.toFloat())
                        audioManager.setStreamVolume(AudioManager.STREAM_MUSIC, volumeAccum.toInt(), 0)
                    }
                    return true
                }
            }
        )
        playerView.setOnTouchListener { _, event ->
            detector.onTouchEvent(event)
            false
        }
    }

    private fun validateMediaUri(raw: String): Uri? {
        if (raw.isEmpty()) return null
        val parsed = Uri.parse(raw)
        val scheme = parsed.scheme?.lowercase()
        if (scheme == "http" || scheme == "https") {
            return if (!parsed.host.isNullOrBlank()) parsed else null
        }
        return try {
            val root = filesDir.canonicalFile
            val target = File(raw).canonicalFile
            if (target.isFile && target.path.startsWith(root.path + File.separator)) {
                Uri.fromFile(target)
            } else {
                null
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun parseHeaders(raw: String?): Map<String, String> {
        if (raw.isNullOrBlank()) return emptyMap()
        val result = mutableMapOf<String, String>()
        try {
            val obj = JSONObject(raw)
            val keys = obj.keys()
            while (keys.hasNext()) {
                val key = keys.next().trim()
                val value = obj.optString(key).replace("\r", " ").replace("\n", " ").trim()
                if (key.isNotEmpty() && value.isNotEmpty() && key.lowercase() !in BLOCKED_HEADERS) {
                    result[key] = value
                }
            }
        } catch (_: Exception) {
        }
        return result
    }

    private fun parseSubtitles(raw: String?): List<MediaItem.SubtitleConfiguration> {
        if (raw.isNullOrBlank()) return emptyList()
        val configs = mutableListOf<MediaItem.SubtitleConfiguration>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length().coerceAtMost(6)) {
                val item = arr.optJSONObject(i) ?: continue
                val subUrl = item.optString("url").trim()
                val uri = validateMediaUri(subUrl) ?: continue
                val lowerPath = subUrl.substringBefore('?').substringBefore('#').lowercase()
                val mime = when {
                    lowerPath.endsWith(".vtt") -> MimeTypes.TEXT_VTT
                    lowerPath.endsWith(".ass") || lowerPath.endsWith(".ssa") -> MimeTypes.TEXT_SSA
                    else -> MimeTypes.APPLICATION_SUBRIP
                }
                val builder = MediaItem.SubtitleConfiguration.Builder(uri).setMimeType(mime)
                val lang = item.optString("lang").trim()
                if (lang.isNotEmpty()) builder.setLanguage(lang)
                val label = item.optString("title").trim()
                if (label.isNotEmpty()) builder.setLabel(label)
                configs.add(builder.build())
            }
        } catch (_: Exception) {
        }
        return configs
    }

    private fun registerNetworkRecovery() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                mainHandler.post {
                    val resumePos = reconnectPositionMs ?: return@post
                    val exo = player ?: return@post
                    reconnectPositionMs = null
                    exo.seekTo(resumePos)
                    exo.prepare()
                    exo.playWhenReady = true
                }
            }
        }
        try {
            cm.registerDefaultNetworkCallback(callback)
            networkCallback = callback
        } catch (_: SecurityException) {
        } catch (_: RuntimeException) {
        }
    }

    private fun pushNativeState() {
        val exo = player ?: return
        val posSecs = exo.currentPosition.coerceAtLeast(0L) / 1000.0
        val durMs = exo.duration
        val durSecs = if (durMs > 0L) durMs / 1000.0 else 0.0
        val bufferedSecs = exo.bufferedPosition.coerceAtLeast(0L) / 1000.0
        val buffering = exo.playbackState == Player.STATE_BUFFERING
        val paused = !exo.playWhenReady
        try {
            nativeOnPlayerState(posSecs, durSecs, bufferedSecs, paused, buffering)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        val exo = player ?: return super.onKeyDown(keyCode, event)
        return when (keyCode) {
            KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> {
                exo.seekTo((exo.currentPosition + 10_000L).coerceAtMost(exo.duration.coerceAtLeast(0L)))
                true
            }
            KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_MEDIA_REWIND -> {
                exo.seekTo((exo.currentPosition - 10_000L).coerceAtLeast(0L))
                true
            }
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE, KeyEvent.KEYCODE_DPAD_CENTER -> {
                if (exo.isPlaying) exo.pause() else exo.play()
                true
            }
            else -> super.onKeyDown(keyCode, event)
        }
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && player?.isPlaying == true) {
            try {
                enterPictureInPictureMode(
                    PictureInPictureParams.Builder()
                        .setAspectRatio(Rational(16, 9))
                        .build()
                )
            } catch (_: IllegalStateException) {
            }
        }
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: Configuration
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        playerView.useController = !isInPictureInPictureMode
    }

    override fun onStop() {
        super.onStop()
        val inPip = Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && isInPictureInPictureMode
        if (!inPip || isFinishing) {
            player?.pause()
            pushNativeState()
        }
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(pollRunnable)
        networkCallback?.let { cb ->
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            try {
                cm?.unregisterNetworkCallback(cb)
            } catch (_: IllegalArgumentException) {
            }
            networkCallback = null
        }
        playerView.player = null
        player?.release()
        player = null
        try {
            nativeOnPlayerClosed()
        } catch (_: UnsatisfiedLinkError) {
        }
        super.onDestroy()
    }
}
