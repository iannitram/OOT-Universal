/* Authored synthetic coverage for the selected ReLink POSIX GDI rectangle clip. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "windows.h"

_Static_assert(FW_HEAVY == 900, "FW_HEAVY must match Win32");
_Static_assert(VK_SCROLL == 0x91, "VK_SCROLL must match Win32");

static char executable_path[MAX_PATH];

DWORD GetModuleFileNameA(HMODULE module, LPSTR output, DWORD capacity) {
    (void)module;
    if (!output || !capacity) return 0;
    const size_t length = strlen(executable_path);
    if (length >= capacity) return 0;
    memcpy(output, executable_path, length + 1);
    return (DWORD)length;
}

#define REQUIRE(condition, message) \
    do { \
        if (!(condition)) { \
            fprintf(stderr, "FAIL: %s\n", message); \
            return 1; \
        } \
    } while (0)

typedef struct {
    HDC dc;
    HBITMAP bitmap;
    uint32_t *pixels;
    int width;
    int height;
} Canvas;

static int canvas_create(Canvas *canvas, int width, int height) {
    BITMAPINFO info = {0};
    info.bmiHeader.biSize = sizeof info.bmiHeader;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    canvas->dc = CreateCompatibleDC(NULL);
    canvas->bitmap = CreateDIBSection(canvas->dc, &info, DIB_RGB_COLORS,
                                      (void **)&canvas->pixels, NULL, 0);
    canvas->width = width;
    canvas->height = height;
    if (!canvas->dc || !canvas->bitmap || !canvas->pixels) return 0;
    return SelectObject(canvas->dc, canvas->bitmap) == NULL;
}

static void canvas_destroy(Canvas *canvas) {
    DeleteDC(canvas->dc);
    DeleteObject(canvas->bitmap);
}

static int pixels_are(const Canvas *canvas, RECT rect, uint32_t color) {
    for (int y = 0; y < canvas->height; y++) {
        for (int x = 0; x < canvas->width; x++) {
            const int inside = x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
            if (canvas->pixels[(size_t)y * (size_t)canvas->width + (size_t)x] != (inside ? color : 0))
                return 0;
        }
    }
    return 1;
}

static int fill_entire_canvas(Canvas *canvas, HBRUSH brush) {
    const RECT all = {0, 0, canvas->width, canvas->height};
    return FillRect(canvas->dc, &all, brush);
}

static int test_color_channels(void) {
    const COLORREF color = RGB(0x12, 0x34, 0x56);
    REQUIRE(GetRValue(color) == 0x12, "GetRValue uses the low color byte");
    REQUIRE(GetGValue(color) == 0x34, "GetGValue uses the middle color byte");
    REQUIRE(GetBValue(color) == 0x56, "GetBValue uses the high color byte");
    return 0;
}

static int test_fill_regions(void) {
    Canvas canvas = {0};
    REQUIRE(canvas_create(&canvas, 10, 8), "create fill canvas");
    const COLORREF color = RGB(0x12, 0x34, 0x56);
    const uint32_t pixel = 0x00123456u;
    HBRUSH brush = CreateSolidBrush(color);
    REQUIRE(brush != NULL, "create fill brush");

    HRGN clip = CreateRectRgn(3, 2, 7, 6);
    REQUIRE(clip != NULL, "create rectangular clip");
    REQUIRE(SelectClipRgn(canvas.dc, clip) == SIMPLEREGION, "select rectangular clip");
    REQUIRE(DeleteObject(clip), "delete selected region object");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill after deleting selected region");
    REQUIRE(pixels_are(&canvas, (RECT){3, 2, 7, 6}, pixel),
            "selection owns a clip copy and fill is clipped to its half-open rectangle");

    memset(canvas.pixels, 0, (size_t)canvas.width * (size_t)canvas.height * sizeof *canvas.pixels);
    HRGN inverted = CreateRectRgn(7, 6, 3, 2);
    REQUIRE(inverted != NULL, "create inverted rectangle");
    REQUIRE(SelectClipRgn(canvas.dc, inverted) == SIMPLEREGION, "select normalized inverted rectangle");
    REQUIRE(DeleteObject(inverted), "delete inverted region object");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill normalized inverted rectangle");
    REQUIRE(pixels_are(&canvas, (RECT){3, 2, 7, 6}, pixel), "normalize both rectangle axes");

    memset(canvas.pixels, 0, (size_t)canvas.width * (size_t)canvas.height * sizeof *canvas.pixels);
    HRGN partial = CreateRectRgn(-2, -1, 3, 4);
    REQUIRE(partial != NULL, "create partially negative region");
    REQUIRE(SelectClipRgn(canvas.dc, partial) == SIMPLEREGION, "select partially negative region");
    REQUIRE(DeleteObject(partial), "delete partially negative region object");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill partially negative region");
    REQUIRE(pixels_are(&canvas, (RECT){0, 0, 3, 4}, pixel), "clip negative bounds at the bitmap origin");

    memset(canvas.pixels, 0, (size_t)canvas.width * (size_t)canvas.height * sizeof *canvas.pixels);
    HRGN empty = CreateRectRgn(2, 2, 2, 7);
    REQUIRE(empty != NULL, "create zero-width region");
    REQUIRE(SelectClipRgn(canvas.dc, empty) == NULLREGION, "zero-area region reports NULLREGION");
    REQUIRE(DeleteObject(empty), "delete empty region object");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill with empty region selected");
    REQUIRE(pixels_are(&canvas, (RECT){0, 0, 0, 0}, pixel), "empty region draws no pixels");

    HRGN outside = CreateRectRgn(20, 20, 25, 25);
    REQUIRE(outside != NULL, "create out-of-bounds region");
    REQUIRE(SelectClipRgn(canvas.dc, outside) == SIMPLEREGION,
            "nonempty out-of-bounds region remains a simple region");
    REQUIRE(DeleteObject(outside), "delete out-of-bounds region object");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill with out-of-bounds region selected");
    REQUIRE(pixels_are(&canvas, (RECT){0, 0, 0, 0}, pixel), "out-of-bounds region draws no pixels");

    HRGN first = CreateRectRgn(1, 1, 4, 4);
    HRGN replacement = CreateRectRgn(6, 2, 9, 6);
    REQUIRE(first && replacement, "create replacement regions");
    REQUIRE(SelectClipRgn(canvas.dc, first) == SIMPLEREGION, "select initial region");
    REQUIRE(SelectClipRgn(canvas.dc, replacement) == SIMPLEREGION, "replace selected region");
    REQUIRE(DeleteObject(first) && DeleteObject(replacement), "delete replaced region objects");
    REQUIRE(SelectClipRgn(canvas.dc, (HRGN)brush) == ERROR, "reject wrong GDI object type");
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill after invalid region selection");
    REQUIRE(pixels_are(&canvas, (RECT){6, 2, 9, 6}, pixel), "invalid selection preserves the previous clip");

    REQUIRE(SelectClipRgn(canvas.dc, NULL) == SIMPLEREGION, "NULL resets clipping");
    memset(canvas.pixels, 0, (size_t)canvas.width * (size_t)canvas.height * sizeof *canvas.pixels);
    REQUIRE(fill_entire_canvas(&canvas, brush), "fill after clip reset");
    REQUIRE(pixels_are(&canvas, (RECT){0, 0, 10, 8}, pixel), "reset restores the full bitmap bounds");

    DeleteObject(brush);
    canvas_destroy(&canvas);
    return 0;
}

static int test_text_clipping(void) {
    Canvas reference = {0}, clipped = {0};
    REQUIRE(canvas_create(&reference, 64, 32) && canvas_create(&clipped, 64, 32), "create text canvases");
    HFONT font = CreateFontA(-14, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET,
                             OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY,
                             DEFAULT_PITCH, "DejaVu Sans");
    REQUIRE(font != NULL, "create test font");
    REQUIRE(SelectObject(reference.dc, font) == NULL && SelectObject(clipped.dc, font) == NULL,
            "select test font");
    const COLORREF text_color = RGB(0xD0, 0x60, 0x20);
    SetTextColor(reference.dc, text_color);
    SetTextColor(clipped.dc, text_color);
    REQUIRE(TextOutA(reference.dc, 8, 3, "X", 1), "render unclipped reference glyph");

    int left = reference.width, top = reference.height, right = 0, bottom = 0;
    for (int y = 0; y < reference.height; y++) {
        for (int x = 0; x < reference.width; x++) {
            if (reference.pixels[(size_t)y * (size_t)reference.width + (size_t)x]) {
                if (x < left) left = x;
                if (y < top) top = y;
                if (x + 1 > right) right = x + 1;
                if (y + 1 > bottom) bottom = y + 1;
            }
        }
    }
    REQUIRE(right - left > 2 && bottom - top > 2,
            "system DejaVu test font is required and must render a visible reference glyph");

    const RECT clip_rect = {left + 1, top + 1, right - 1, bottom - 1};
    HRGN clip = CreateRectRgn(clip_rect.left, clip_rect.top, clip_rect.right, clip_rect.bottom);
    REQUIRE(clip != NULL, "create glyph clip region");
    REQUIRE(SelectClipRgn(clipped.dc, clip) == SIMPLEREGION, "select glyph clip region");
    REQUIRE(DeleteObject(clip), "delete selected glyph clip region");
    REQUIRE(TextOutA(clipped.dc, 8, 3, "X", 1), "render clipped glyph");

    int inside_pixels = 0, outside_pixels = 0;
    for (int y = 0; y < reference.height; y++) {
        for (int x = 0; x < reference.width; x++) {
            const size_t offset = (size_t)y * (size_t)reference.width + (size_t)x;
            const int inside = x >= clip_rect.left && x < clip_rect.right && y >= clip_rect.top && y < clip_rect.bottom;
            if (inside) {
                if (reference.pixels[offset]) inside_pixels++;
                REQUIRE(clipped.pixels[offset] == reference.pixels[offset],
                        "TextOutA preserves reference pixels inside the clip");
            } else {
                if (reference.pixels[offset]) outside_pixels++;
                REQUIRE(clipped.pixels[offset] == 0, "TextOutA leaves pixels outside the clip untouched");
            }
        }
    }
    REQUIRE(inside_pixels > 0 && outside_pixels > 0,
            "glyph fixture must exercise both visible and clipped text pixels");

    DeleteObject(font);
    canvas_destroy(&reference);
    canvas_destroy(&clipped);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 1) return 2;
    const size_t length = strlen(argv[0]);
    if (length >= sizeof executable_path) return 2;
    memcpy(executable_path, argv[0], length + 1);
    if (test_color_channels() || test_fill_regions() || test_text_clipping()) return 1;
    puts("PASS: synthetic GDI rectangles, clipping, ownership, reset, colors, and text");
    return 0;
}
