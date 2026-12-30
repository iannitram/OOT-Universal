// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/NativeLib.java. From iannitram/ACNH-Universal android/java Home.java (L41-50, the CPU guard) at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), moved into a class of its own.
//
// The port's native library, loaded only on a processor that can run it. A launcher activity that has native methods
// touches NativeLib.CPU_MISSING first (in a static block, or before its first native call): when it is not empty the
// library was not loaded, no native method may be called, and the launcher says which feature the device lacks.
// Without this guard an older processor ends the app with an illegal instruction before anything is shown.
package io.github.iannitram.oot_universal;

final class NativeLib {
    private NativeLib() {}

    // What this device's processor lacks ("" when nothing). Change CpuFeatures.ARMV8_1 to the port's own list when
    // the library is built for another -march.
    static final String CPU_MISSING = CpuFeatures.missing(CpuFeatures.readCpuinfo(), CpuFeatures.ARMV8_1);

    static {
        if (CPU_MISSING.isEmpty()) System.loadLibrary("oot_launcher");
    }

    // Whether the library is loaded: false on a processor that lacks CPU_MISSING.
    static boolean loaded() {
        return CPU_MISSING.isEmpty();
    }
}
