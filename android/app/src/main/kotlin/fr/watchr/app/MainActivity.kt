package fr.watchr.app

import android.app.NativeActivity
import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle

class MainActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uiModeManager = getSystemService(Context.UI_MODE_SERVICE) as? UiModeManager
        val isTv = uiModeManager?.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION
        if (isTv) {
            android.system.Os.setenv("WATCHR_TV_MODE", "1", true)
        }
    }

    fun launchPlayer(
        url: String,
        title: String,
        startPositionMs: Long,
        bufferProfile: String = "travel",
        headersJson: String = "{}",
        subtitlesJson: String = "[]"
    ) {
        val intent = Intent(this, PlayerActivity::class.java).apply {
            putExtra(PlayerActivity.EXTRA_URL, url)
            putExtra(PlayerActivity.EXTRA_TITLE, title)
            putExtra(PlayerActivity.EXTRA_START_MS, startPositionMs)
            putExtra(PlayerActivity.EXTRA_BUFFER_PROFILE, bufferProfile)
            putExtra(PlayerActivity.EXTRA_HEADERS_JSON, headersJson)
            putExtra(PlayerActivity.EXTRA_SUBTITLES_JSON, subtitlesJson)
        }
        startActivity(intent)
    }
}
