// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/tests/CpuFeaturesTest.java, written for iannitram/universal-libs.
//
// CpuFeatures.java on synthetic /proc/cpuinfo text (the same cases as universal-android's cpu tests). Needs a JDK,
// not android.jar: templates/android/tools/java_tests.sh runs it.
package io.github.iannitram.oot_universal;

public class CpuFeaturesTest {
    private static int failed;

    private static void eq(String want, String got, String what) {
        if (want.equals(got)) return;
        failed++;
        System.err.println("FAILED: " + what + ": got '" + got + "', want '" + want + "'");
    }

    public static void main(String[] args) {
        String v80 = "processor\t: 0\nBogoMIPS\t: 38.40\n"
                + "Features\t: fp asimd evtstrm aes pmull sha1 sha2 crc32 cpuid\nCPU part\t: 0xd03\n";
        String v82 = "processor\t: 0\n"
                + "Features\t: fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc\n"
                + "CPU part\t: 0xd05\n";
        String arm32 = "Processor\t: ARMv7 Processor rev 4 (v7l)\nFeatures\t: half thumb fastmult vfp edsp neon vfpv3\n";
        eq("atomics", CpuFeatures.missing(v80, CpuFeatures.ARMV8_1), "an ARMv8.0 processor");
        eq("", CpuFeatures.missing(v82, CpuFeatures.ARMV8_1), "an ARMv8.2 processor");
        eq("", CpuFeatures.missing(arm32, CpuFeatures.ARMV8_1), "a 32-bit list refuses nothing");
        eq("", CpuFeatures.missing("processor\t: 0\n", CpuFeatures.ARMV8_1), "no Features line refuses nothing");
        eq("", CpuFeatures.missing("", CpuFeatures.ARMV8_1), "unreadable refuses nothing");
        eq("", CpuFeatures.missing(v80 + v82, new String[0]), "nothing required");
        // Only the first Features line counts, and a port may ask for more.
        eq("atomics", CpuFeatures.missing(v80 + v82, CpuFeatures.ARMV8_1), "the first Features line");
        eq("sve", CpuFeatures.missing(v82, new String[] {"atomics", "sve"}), "a longer list");
        eq("atomics", CpuFeatures.missing("Features asimd fp\n", CpuFeatures.ARMV8_1), "no colon: the whole line");
        if (failed > 0) {
            System.err.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("CpuFeaturesTest: all passed");
    }
}
