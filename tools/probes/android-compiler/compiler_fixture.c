/* Authored self-contained C fixture compiled in memory by the Android TinyCC
 * feasibility probe. Input 99 loops indefinitely to exercise isolated worker
 * process cancellation; all other inputs compute a deterministic affine value
 * (input 11 -> 40) with zero external standard-library references.
 */
int oot_compiler_fixture(int input) {
    if (input == 99) {
        for (;;) {
        }
    }
    return input * 3 + 7;
}
