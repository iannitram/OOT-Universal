// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/tests/HomeArrivalTest.java. From iannitram/ACNH-Universal tests/HomeArrivalTest.java at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), with game-neutral case names.
//
// What the launcher does when it comes up while the game may be running (HomeArrival.java). Needs a JDK, not
// android.jar: templates/android/tools/java_tests.sh runs it.
package io.github.iannitram.oot_universal;

public class HomeArrivalTest {
    private static int failed;

    private static void expect(int want, boolean cpuOk, boolean error, boolean running, boolean restart, String what) {
        int got = HomeArrival.decide(cpuOk, error, running, restart);
        if (got == want) return;
        failed++;
        System.err.println("FAILED: " + what + ": got " + got + ", want " + want);
    }

    public static void main(String[] args) {
        final int on = HomeArrival.CARRY_ON, back = HomeArrival.BACK_TO_GAME, end = HomeArrival.END_GAME;
        // A fresh start asked for while the game runs ends it, never a second NativeActivity.
        expect(end, true, false, true, true, "fresh start while the game runs");
        // Anything else that brings the launcher up while the game runs gives way to the game.
        expect(back, true, false, true, false, "launcher icon or notification while the game runs");
        // No game running: the launcher as usual.
        expect(on, true, false, false, true, "fresh start with no game running");
        expect(on, true, false, false, false, "launcher icon with no game running");
        // An error the game sends is shown, fresh start or not.
        expect(on, true, true, true, false, "the game's own error");
        expect(on, true, true, true, true, "the game's own error with a fresh start");
        // A processor that cannot run the native code: no game, the launcher says why.
        expect(on, false, false, true, true, "processor too old, fresh start");
        expect(on, false, false, true, false, "processor too old");
        if (failed > 0) {
            System.err.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("HomeArrivalTest: all passed");
    }
}
