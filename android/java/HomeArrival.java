// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/HomeArrival.java. From iannitram/ACNH-Universal android/java HomeArrival.java at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), with `pick` renamed and the
// comments made game-neutral.
//
// What the port's launcher activity does when it comes up, as far as a game already running in this process decides
// it. The one rule: never start a second NativeActivity on a running game's window, which freezes the picture for
// good. Plain Java with no Android classes, so tests/HomeArrivalTest.java checks it on a computer. The launcher screen
// that calls decide() is the port's own (or the install front end's); it is not templated here.
package io.github.iannitram.oot_universal;

final class HomeArrival {
    private HomeArrival() {}

    // The launcher's normal start: its own screen, or the port's own start step and then the game.
    static final int CARRY_ON = 0;
    // Back to the game: it is running, and a second NativeActivity on its window would freeze the picture.
    static final int BACK_TO_GAME = 1;
    // The launcher was asked for a fresh start (a shortcut or a button that must show the launcher's own screen) while
    // the game runs: the game ends as when Android destroys it, and the launcher comes back in a new process.
    static final int END_GAME = 2;

    // `cpuOk`: the native code runs on this processor (without it there is no game to run). `error`: the game itself
    // sent the launcher a reason it cannot start, which is shown. `gameRunning`: the port's native "is the game
    // running in this process" answer. `restartRequested`: the intent asks for the launcher's own screen.
    static int decide(boolean cpuOk, boolean error, boolean gameRunning, boolean restartRequested) {
        if (!cpuOk || error || !gameRunning) return CARRY_ON;
        return restartRequested ? END_GAME : BACK_TO_GAME;
    }
}
