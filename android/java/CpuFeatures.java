// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/CpuFeatures.java. From iannitram/ACNH-Universal android/java Home.java (cpuMissing, L41-70) at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), with the list of features made the
// caller's and the text passed in.
//
// Whether this device's ARM processor has what the native library was compiled for, from the text of /proc/cpuinfo.
// It must run before System.loadLibrary: a library built for armv8.1-a or later stops with an illegal instruction as
// it loads on an older processor, so no native code can make this check. The same rule as universal-android's
// cpu_missing (crates/android/src/cpu.rs, where that module has landed). Plain Java with no Android classes, so
// tests/CpuFeaturesTest.java checks it on a computer.
package io.github.iannitram.oot_universal;

import java.io.BufferedReader;
import java.io.FileReader;
import java.util.Arrays;
import java.util.List;

final class CpuFeatures {
    private CpuFeatures() {}

    // What a library built for armv8.1-a or later (armv8.2-a+crypto included) needs: the LSE atomic instructions.
    // Only "atomics" is asked: kernels report it (Linux 4.4, 4.9, 4.14 and 4.19 looked at), and no ARMv8.0 processor
    // has it. The Features line is what the kernel knows of, not what the processor has: 4.9 kernels never list lrcpc,
    // which the Snapdragon 845, 710 and 670 have, and others stay out of the list for the same reason. ARMv8.1 also has
    // CRC32; crypto (AES, PMULL) is better checked by the code that uses it. A port built for another -march (the
    // potn-dev templates/universal/docs/toolchain.md settings) passes its own list.
    static final String[] ARMV8_1 = {"atomics"};

    // The first feature in `required` this processor lacks, or "" when nothing is missing, the text is not a 64-bit
    // ARM's (a 32-bit list says neon, not asimd), or it has no Features line. The first line starting with "Features"
    // is read; its list is what follows the first ':' (the whole line when there is none), split on white space.
    static String missing(String cpuinfo, String[] required) {
        for (String line : cpuinfo.split("\n")) {
            if (!line.startsWith("Features")) continue;
            List<String> have = Arrays.asList(line.substring(line.indexOf(':') + 1).trim().split("\\s+"));
            if (!have.contains("asimd")) return "";
            for (String f : required)
                if (!have.contains(f)) return f;
            return "";
        }
        return "";
    }

    // /proc/cpuinfo's text; "" when it cannot be read, which refuses no device.
    static String readCpuinfo() {
        StringBuilder text = new StringBuilder();
        try (BufferedReader r = new BufferedReader(new FileReader("/proc/cpuinfo"))) {
            for (String line; (line = r.readLine()) != null;) text.append(line).append('\n');
        } catch (Exception e) {
            return "";
        }
        return text.toString();
    }
}
