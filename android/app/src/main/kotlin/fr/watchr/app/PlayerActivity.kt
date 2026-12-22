package fr.watchr.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.WindowManager
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.ui.PlayerView

class PlayerActivity : AppCompatActivity() {
    companion object {
        const val EXTRA_URL = "watchr.url"
        const val EXTRA_TITLE = "watchr.title"
        const val EXTRA_START_MS = "watchr.start_ms"
        private const val POLL_INTERVAL_MS = 500L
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

        val url = intent.getStringExtra(EXTRA_URL) ?: return finish()
        val title = intent.getStringExtra(EXTRA_TITLE) ?: "WatchR"
        val startMs = intent.getLongExtra(EXTRA_START_MS, 0L).coerceAtLeast(0L)

        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(120_000, 300_000, 2_500, 5_000)
            .setBackBuffer(60_000, true)
            .setTargetBufferBytes(256 * 1024 * 1024)
            .setPrioritizeTimeOverSizeThresholds(false)
            .build()
        val dataSourceFactory = DefaultHttpDataSource.Factory()
            .setConnectTimeoutMs(30_000)
            .setReadTimeoutMs(30_000)
            .setAllowCrossProtocolRedirects(true)
        val mediaSourceFactory = DefaultMediaSourceFactory(dataSourceFactory)
            .setLoadErrorHandlingPolicy(DefaultLoadErrorHandlingPolicy(6))

        val exo = ExoPlayer.Builder(this)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(mediaSourceFactory)
            .build().also { p ->
            val mediaItem = MediaItem.Builder()
                .setUri(Uri.parse(url))
                .setMediaMetadata(MediaMetadata.Builder().setTitle(title).build())
                .build()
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
        registerNetworkRecovery()
        mainHandler.postDelayed(pollRunnable, POLL_INTERVAL_MS)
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

    override fun onStop() {
        super.onStop()
        player?.pause()
        pushNativeState()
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
