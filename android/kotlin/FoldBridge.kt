// SPDX-License-Identifier: MIT
// Template from iannitram/universal-libs docs/platforms/android/FoldBridge.kt (pipeline issue #384).
//
// Fold and window bridge for a NativeActivity port. Copy it into the app, replace io.github.iannitram.oot_universal and
// oot_launcher, rename the class if you like, and point the manifest's activity at it (keep
// resizeableActivity="true" and configChanges covering orientation|screenSize|smallestScreenSize|
// screenLayout|density, so a fold, unfold or resize does not recreate the activity).
//
// What it does: every time the window or the fold changes, it sends the current window, the
// largest window this display allows, the density and the first FoldingFeature in ONE native
// call. The native side pushes that into universal_core::display::Debounce and acts once the
// burst settles. It reads no model names: size, density and the fold are all it needs.
//
// Gradle dependencies (pick the current stable versions):
//   implementation("androidx.window:window:<version>")
//   implementation("androidx.lifecycle:lifecycle-runtime-ktx:<version>")
//   implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:<version>")
//
// NativeActivity is a plain Activity, not a LifecycleOwner, so this class carries its own
// LifecycleRegistry. That gives it lifecycleScope and repeatOnLifecycle like any AndroidX
// activity: fold updates are collected while the activity is started and stop when it stops.
//
// Fold state encoding (universal_android::fold::FoldState::from_raw reads it):
//   0 = no folding feature in this window (FoldState::None; also a phone folded shut)
//   1 = FoldingFeature.State.FLAT (FoldState::Flat)
//   2 = FoldingFeature.State.HALF_OPENED (FoldState::HalfOpened)
// foldVertical is FoldingFeature.Orientation.VERTICAL, foldSeparating is isSeparating, and
// foldX/foldY/foldW/foldH are the feature's bounds in window pixels; all zero with no fold.
// Use the fold for the device class and hinge-safe UI only. The render size follows the window:
// FoldingFeature has no "cover screen" value.
//
// The native function (C, JNI-escaped name where '_' becomes '_1'), for a port that does not
// register it with RegisterNatives:
//   Java_io_github_iannitram_oot_1universal_DisplayActivity_nativeDisplayChanged(
//       JNIEnv*, jobject, jint winW, jint winH, jint maxW, jint maxH, jint densityDpi,
//       jint foldState, jboolean foldVertical, jboolean foldSeparating,
//       jint foldX, jint foldY, jint foldW, jint foldH)
// It runs on the UI thread: copy the values and hand them to the game thread, never render here.
// Build the fold with universal_android::fold::Fold::from_bridge(foldState, foldVertical,
// foldSeparating, foldX, foldY, foldW, foldH).

package io.github.iannitram.oot_universal

import android.app.NativeActivity
import android.content.res.Configuration
import android.os.Bundle
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import androidx.window.layout.WindowMetricsCalculator
import kotlinx.coroutines.launch

class DisplayActivity : NativeActivity(), LifecycleOwner {
    private val registry = LifecycleRegistry(this)
    override val lifecycle: Lifecycle
        get() = registry

    // The last layout androidx.window reported, so a configuration change re-sends the fold too.
    private var lastLayout: WindowLayoutInfo? = null

    private external fun nativeDisplayChanged(
        winW: Int,
        winH: Int,
        maxW: Int,
        maxH: Int,
        densityDpi: Int,
        foldState: Int,
        foldVertical: Boolean,
        foldSeparating: Boolean,
        foldX: Int,
        foldY: Int,
        foldW: Int,
        foldH: Int,
    )

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        registry.handleLifecycleEvent(Lifecycle.Event.ON_CREATE)
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                WindowInfoTracker.getOrCreate(this@DisplayActivity)
                    .windowLayoutInfo(this@DisplayActivity)
                    .collect { layout ->
                        lastLayout = layout
                        push()
                    }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        registry.handleLifecycleEvent(Lifecycle.Event.ON_START)
        push()
    }

    override fun onResume() {
        super.onResume()
        registry.handleLifecycleEvent(Lifecycle.Event.ON_RESUME)
    }

    override fun onPause() {
        registry.handleLifecycleEvent(Lifecycle.Event.ON_PAUSE)
        super.onPause()
    }

    override fun onStop() {
        registry.handleLifecycleEvent(Lifecycle.Event.ON_STOP)
        super.onStop()
    }

    override fun onDestroy() {
        registry.handleLifecycleEvent(Lifecycle.Event.ON_DESTROY)
        super.onDestroy()
    }

    // Rotation, density, split-screen and a fold on a device whose fold is outside the window
    // all land here without a new layout; send the window again with the last fold.
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        push()
    }

    private fun push() {
        val calc = WindowMetricsCalculator.getOrCreate()
        val cur = calc.computeCurrentWindowMetrics(this).bounds
        // The largest window this display allows: the device class reads this, so a half-width
        // split-screen does not demote a tablet. Below API 30 androidx.window works it out.
        val max = calc.computeMaximumWindowMetrics(this).bounds
        val fold = lastLayout?.displayFeatures?.filterIsInstance<FoldingFeature>()?.firstOrNull()
        val state = when (fold?.state) {
            FoldingFeature.State.FLAT -> FOLD_FLAT
            FoldingFeature.State.HALF_OPENED -> FOLD_HALF_OPENED
            else -> FOLD_NONE
        }
        val b = fold?.bounds
        nativeDisplayChanged(
            cur.width(), cur.height(), max.width(), max.height(),
            resources.configuration.densityDpi,
            state,
            fold?.orientation == FoldingFeature.Orientation.VERTICAL,
            fold?.isSeparating ?: false,
            b?.left ?: 0, b?.top ?: 0, b?.width() ?: 0, b?.height() ?: 0,
        )
    }

    companion object {
        const val FOLD_NONE = 0
        const val FOLD_FLAT = 1
        const val FOLD_HALF_OPENED = 2

        init {
            // NativeActivity loads the library itself; loading it here as well lets the JVM
            // find nativeDisplayChanged by its JNI name. Loading the same library twice is a no-op.
            System.loadLibrary("oot_launcher")
        }
    }
}
