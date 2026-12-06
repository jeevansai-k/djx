package dev.djx.djx

import android.content.Context
import android.os.Bundle
import com.ryanheise.audioservice.AudioServiceActivity

// AudioServiceActivity shares one Flutter engine with the media service, so playback and the
// notification keep working when the activity goes to the background.
class MainActivity : AudioServiceActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        // Before the Flutter engine starts Dart: the Rust audio engine (cpal/AAudio) needs the
        // JavaVM and application Context registered with ndk-context.
        initNative(applicationContext)
        super.onCreate(savedInstanceState)
    }

    companion object {
        init {
            System.loadLibrary("djx_core")
        }

        @JvmStatic
        private external fun initNative(context: Context)
    }
}
