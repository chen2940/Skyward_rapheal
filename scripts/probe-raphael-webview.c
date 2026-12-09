#include <glib.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <wpe/webkit.h>
#include <wpe/headless/wpe-headless.h>

static GMainLoop *loop;
static int result = 1;

static void snapshot_ready(GObject *object, GAsyncResult *ready, gpointer unused)
{
    (void)unused;
    g_autoptr(GError) error = NULL;
    g_autoptr(WebKitImage) image = webkit_web_view_get_snapshot_finish(WEBKIT_WEB_VIEW(object), ready, &error);
    if (!image) {
        fprintf(stderr, "snapshot: %s\n", error->message);
        goto finished;
    }
    GBytes *pixels = webkit_image_as_bytes(image);
    gsize size;
    const guint8 *data = g_bytes_get_data(pixels, &size);
    const int width = webkit_image_get_width(image), height = webkit_image_get_height(image);
    const guint stride = webkit_image_get_stride(image);
    if (width != 320 || height != 240 || stride < 1280 || size < (gsize)height * stride)
        goto finished;
    const guint8 expected[] = {18, 52, 86, 255};
    const guint8 *sample = data + 50u * stride + 50u * 4u;
    if (memcmp(sample, expected, 4) && !(sample[0] == 86 && sample[1] == 52 && sample[2] == 18 && sample[3] == 255)) {
        fprintf(stderr, "unexpected sample: %u,%u,%u,%u\n", sample[0], sample[1], sample[2], sample[3]);
        goto finished;
    }
    const gboolean bgra = sample[0] == 86;
    if (printf("P6\n%d %d\n255\n", width, height) < 0)
        goto finished;
    for (int row = 0; row < height; ++row) {
        guint8 rgb[320 * 3];
        for (int col = 0; col < width; ++col) {
            const guint8 *pixel = data + (gsize)row * stride + (gsize)col * 4;
            rgb[col * 3] = pixel[bgra ? 2 : 0];
            rgb[col * 3 + 1] = pixel[1];
            rgb[col * 3 + 2] = pixel[bgra ? 0 : 2];
        }
        if (fwrite(rgb, 1, sizeof(rgb), stdout) != sizeof(rgb))
            goto finished;
    }
    if (!fflush(stdout))
        result = 0;
finished:
    g_main_loop_quit(loop);
}

static void loaded(WebKitWebView *view, WebKitLoadEvent event, gpointer unused)
{
    (void)unused;
    fprintf(stderr, "WebKit load event: %d\n", event);
    if (event == WEBKIT_LOAD_FINISHED)
        webkit_web_view_get_snapshot(view, WEBKIT_SNAPSHOT_REGION_VISIBLE, WEBKIT_SNAPSHOT_OPTIONS_NONE, NULL, snapshot_ready, NULL);
}

static gboolean failed(WebKitWebView *view, WebKitLoadEvent event, const char *uri, GError *error, gpointer unused)
{
    (void)view;
    (void)uri;
    (void)unused;
    fprintf(stderr, "WebKit load failed at %d: %s\n", event, error->message);
    g_main_loop_quit(loop);
    return TRUE;
}

static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason, gpointer unused)
{
    (void)view;
    (void)unused;
    fprintf(stderr, "WebKit content process terminated: %d\n", reason);
    g_main_loop_quit(loop);
}

static gboolean expired(gpointer unused)
{
    (void)unused;
    fputs("WebKit fixture timed out\n", stderr);
    g_main_loop_quit(loop);
    return G_SOURCE_REMOVE;
}

int main(void)
{
    if (!getuid() || geteuid() != 65534 || getgid() != 65534)
        return 2;
    g_autoptr(GError) error = NULL;
    g_autoptr(WPEDisplay) display = wpe_display_headless_new();
    if (!wpe_display_connect(display, &error)) {
        fprintf(stderr, "display: %s\n", error->message);
        return 3;
    }
    g_autoptr(WebKitNetworkSession) session = webkit_network_session_new_ephemeral();
    g_autoptr(WebKitWebView) view = g_object_new(WEBKIT_TYPE_WEB_VIEW, "display", display, "network-session", session, NULL);
    WPEView *surface = webkit_web_view_get_wpe_view(view);
    if (!surface)
        return 4;
    wpe_view_resized(surface, 320, 240);
    wpe_view_map(surface);
    loop = g_main_loop_new(NULL, FALSE);
    g_signal_connect(view, "load-changed", G_CALLBACK(loaded), NULL);
    g_signal_connect(view, "load-failed", G_CALLBACK(failed), NULL);
    g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);
    g_timeout_add_seconds(15, expired, NULL);
    webkit_web_view_load_html(view,
        "<!doctype html><meta name=viewport content='width=device-width'>"
        "<style>body{margin:0;background:#fff;font:20px sans-serif}"
        "main{display:grid;place-items:center;width:100vw;height:160px;color:white;background:#123456}</style>"
        "<script>document.addEventListener('DOMContentLoaded',()=>{const panel=document.createElement('main');"
        "panel.textContent='Skyward WebKit: JavaScript + CSS';document.body.append(panel)})</script>", NULL);
    g_main_loop_run(loop);
    return result;
}
