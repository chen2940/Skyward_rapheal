#include <glib-unix.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <wpe/webkit.h>
#include <wpe/headless/wpe-headless.h>

typedef struct {
    WebKitWebView *view;
    WPEView *surface;
    GMainLoop *loop;
    int width, height, status;
    gboolean loaded, pending, sent, online;
    guint8 *frame, *previous;
} Session;

static const char fixture[] =
    "<!doctype html><meta name=viewport content='width=device-width, initial-scale=1'>"
    "<style>body{margin:0;background:white;color:#123456;font:20px sans-serif}"
    "main{display:grid;place-items:center;height:145px;background:#123456;color:white}"
    "button,input{display:block;font:inherit;margin:10px;padding:10px;max-width:85%}"
    "input{width:220px;height:26px;border:1px solid currentColor}"
    "section{min-height:120vh;background:linear-gradient(white,#e8f0fa)}</style>"
    "<main><strong>Skyward WebView</strong><span id=status>Starting JavaScript</span></main>"
    "<button id=check>Tap to test</button><input placeholder='Keyboard test'>"
    "<section><img width=64 height=64 alt='Image test' src='data:image/svg+xml,"
    "%3Csvg xmlns=%22http://www.w3.org/2000/svg%22 viewBox=%220 0 10 10%22%3E"
    "%3Ccircle cx=%225%22 cy=%225%22 r=%225%22 fill=%22%23db962b%22/%3E%3C/svg%3E'>"
    "<p>Scroll to test WebKit input.</p></section><footer>End of WebView test</footer>"
    "<script>const label=document.querySelector('#status');label.textContent='JavaScript + CSS active';"
    "document.querySelector('#check').onclick=()=>{label.textContent='Touch received';"
    "document.querySelector('main').style.background='#346b47'};"
    "document.querySelector('input').oninput=(event)=>{label.textContent=event.target.value;"
    "document.querySelector('main').style.background='#70426c'}</script>";

static void load_page(WebKitWebView *view)
{
    const char path[] = "/usr/share/skyward-webview-test.html";
    g_autofree gchar *html = NULL;
    gsize size = 0;
    if (g_file_get_contents(path, &html, &size, NULL) && size > 0 && size <= 64 * 1024) {
        g_autoptr(GBytes) bytes = g_bytes_new(html, size);
        webkit_settings_set_enable_javascript(webkit_web_view_get_settings(view), FALSE);
        webkit_web_view_load_bytes(view, bytes, "text/html", "UTF-8", "https://example.com/");
        fprintf(stderr, "WebKit loading HTTPS test response (%zu bytes)\n", size);
    } else {
        webkit_web_view_load_html(view, fixture, NULL);
    }
}

static gboolean valid_uri(const char *uri)
{
    if (!uri)
        return FALSE;
    g_autoptr(GUri) parsed = g_uri_parse(uri, G_URI_FLAGS_NONE, NULL);
    return parsed && !g_strcmp0(g_uri_get_scheme(parsed), "https") &&
        g_uri_get_host(parsed) && *g_uri_get_host(parsed) && !g_uri_get_userinfo(parsed);
}

static gboolean navigation(WebKitWebView *view, WebKitPolicyDecision *decision, WebKitPolicyDecisionType type, gpointer data)
{
    (void)view;
    Session *session = data;
    if (type == WEBKIT_POLICY_DECISION_TYPE_RESPONSE) {
        if (webkit_response_policy_decision_is_mime_type_supported(WEBKIT_RESPONSE_POLICY_DECISION(decision)))
            return FALSE;
    } else if (type == WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION && session->online) {
        WebKitNavigationAction *action = webkit_navigation_policy_decision_get_navigation_action(WEBKIT_NAVIGATION_POLICY_DECISION(decision));
        const char *uri = webkit_uri_request_get_uri(webkit_navigation_action_get_request(action));
        if (!g_strcmp0(uri, "about:blank") || valid_uri(uri))
            return FALSE;
    } else if (!session->online && type == WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION) {
        return FALSE;
    }
    webkit_policy_decision_ignore(decision);
    return TRUE;
}

static gboolean permission(WebKitWebView *view, WebKitPermissionRequest *request, gpointer data)
{
    (void)view;
    (void)data;
    webkit_permission_request_deny(request);
    return TRUE;
}

static void download(WebKitNetworkSession *network, WebKitDownload *download, gpointer data)
{
    (void)network;
    (void)data;
    webkit_download_cancel(download);
}

static void message(const char tag[4], const char *text)
{
    size_t length = strlen(text);
    if (length > 2048)
        length = 2048;
    guint32 size = GUINT32_TO_LE((guint32)length);
    if (fwrite(tag, 1, 4, stdout) != 4 || fwrite(&size, 1, 4, stdout) != 4 ||
        fwrite(text, 1, length, stdout) != length || fflush(stdout))
        _exit(8);
}

static gboolean failed(WebKitWebView *view, WebKitLoadEvent event, const char *uri, GError *error, gpointer data)
{
    (void)view;
    (void)event;
    (void)uri;
    Session *session = data;
    if (session->online && !g_error_matches(error, WEBKIT_NETWORK_ERROR, WEBKIT_NETWORK_ERROR_CANCELLED))
        message("SWE1", error->message);
    session->loaded = TRUE;
    return FALSE;
}

static void snapshot_ready(GObject *object, GAsyncResult *result, gpointer data)
{
    Session *session = data;
    g_autoptr(GError) error = NULL;
    g_autoptr(WebKitImage) image = webkit_web_view_get_snapshot_finish(WEBKIT_WEB_VIEW(object), result, &error);
    session->pending = FALSE;
    if (!image)
        return;
    const int width = webkit_image_get_width(image), height = webkit_image_get_height(image);
    const guint stride = webkit_image_get_stride(image);
    gsize size;
    const guint8 *pixels = g_bytes_get_data(webkit_image_as_bytes(image), &size);
    if (width != session->width || height != session->height || stride < 4u * width ||
        size < (gsize)(height - 1) * stride + 4u * width)
        return;
    const gsize bytes = (gsize)width * height * 4u;
    for (int row = 0; row < height; ++row) {
        const guint8 *source = pixels + (gsize)row * stride;
        guint8 *dest = session->frame + (gsize)row * width * 4u;
        for (int column = 0; column < width; ++column, source += 4, dest += 4) {
            const guint8 white = 255 - source[3];
            dest[0] = source[2] + white;
            dest[1] = source[1] + white;
            dest[2] = source[0] + white;
            dest[3] = 255;
        }
    }
    if (session->sent && !memcmp(session->frame, session->previous, bytes))
        return;
    if (fwrite("SWV1", 1, 4, stdout) != 4 || fwrite(session->frame, 1, bytes, stdout) != bytes || fflush(stdout)) {
        g_main_loop_quit(session->loop);
        return;
    }
    session->sent = TRUE;
    guint8 *previous = session->previous;
    session->previous = session->frame;
    session->frame = previous;
}

static gboolean snapshot(gpointer data)
{
    Session *session = data;
    if (session->loaded && !session->pending) {
        session->pending = TRUE;
        webkit_web_view_get_snapshot(session->view, WEBKIT_SNAPSHOT_REGION_VISIBLE,
            WEBKIT_SNAPSHOT_OPTIONS_NONE, NULL, snapshot_ready, session);
    }
    return G_SOURCE_CONTINUE;
}

static gboolean timeout(gpointer data)
{
    Session *session = data;
    if (!session->sent) {
        fputs("WebKit first frame timed out\n", stderr);
        session->status = 5;
        g_main_loop_quit(session->loop);
    }
    return G_SOURCE_REMOVE;
}

static void loaded(WebKitWebView *view, WebKitLoadEvent event, gpointer data)
{
    Session *session = data;
    if (event == WEBKIT_LOAD_COMMITTED || event == WEBKIT_LOAD_FINISHED) {
        session->loaded = TRUE;
        const char *uri = webkit_web_view_get_uri(view);
        if (session->online && event == WEBKIT_LOAD_COMMITTED && valid_uri(uri))
            message("SWU1", uri);
    }
}

static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason, gpointer data)
{
    (void)view;
    Session *session = data;
    fprintf(stderr, "WebKit content process terminated: %d\n", reason);
    session->status = 6;
    g_main_loop_quit(session->loop);
}

static gboolean input(int fd, GIOCondition condition, gpointer data)
{
    Session *session = data;
    guint32 command[4];
    if (!(condition & G_IO_IN) || read(fd, command, sizeof(command)) != sizeof(command)) {
        g_main_loop_quit(session->loop);
        return G_SOURCE_REMOVE;
    }
    for (guint index = 0; index < G_N_ELEMENTS(command); ++index)
        command[index] = GUINT32_FROM_LE(command[index]);
    guint32 time = g_get_monotonic_time() / 1000;
    double x = MIN(command[1], (guint)session->width - 1), y = MIN(command[2], (guint)session->height - 1);
    g_autoptr(WPEEvent) event = NULL;
    switch (command[0]) {
    case 1:
        event = wpe_event_pointer_button_new(WPE_EVENT_POINTER_DOWN, session->surface,
            WPE_INPUT_SOURCE_MOUSE, time, 0, 1, x, y, 1);
        wpe_view_event(session->surface, event);
        g_clear_pointer(&event, wpe_event_unref);
        event = wpe_event_pointer_button_new(WPE_EVENT_POINTER_UP, session->surface,
            WPE_INPUT_SOURCE_MOUSE, time, 0, 1, x, y, 0);
        break;
    case 2:
        event = wpe_event_scroll_new(session->surface, WPE_INPUT_SOURCE_TOUCHPAD,
            time, 0, 0, CLAMP((gint32)command[3], -256, 256), TRUE, FALSE, x, y);
        break;
    case 3: {
        guint key = command[1];
        if (!((key >= 32 && key <= 126) || key == 0xff08 || key == 0xff0d))
            break;
        event = wpe_event_keyboard_new(WPE_EVENT_KEYBOARD_KEY_DOWN, session->surface,
            WPE_INPUT_SOURCE_KEYBOARD, time, 0, 0, key);
        wpe_view_event(session->surface, event);
        g_clear_pointer(&event, wpe_event_unref);
        event = wpe_event_keyboard_new(WPE_EVENT_KEYBOARD_KEY_UP, session->surface,
            WPE_INPUT_SOURCE_KEYBOARD, time, 0, 0, key);
        break;
    }
    case 4:
        if (session->online)
            webkit_web_view_reload(session->view);
        else {
            session->loaded = FALSE;
            load_page(session->view);
        }
        break;
    case 5: {
        char uri[2049];
        guint32 length = command[1];
        if (!length || length > 2048) {
            g_main_loop_quit(session->loop);
            return G_SOURCE_REMOVE;
        }
        size_t offset = 0;
        while (offset < length) {
            ssize_t count = read(fd, uri + offset, length - offset);
            if (count <= 0) {
                g_main_loop_quit(session->loop);
                return G_SOURCE_REMOVE;
            }
            offset += count;
        }
        uri[length] = 0;
        if (session->online && !memchr(uri, 0, length) && valid_uri(uri)) {
            message("SWU1", uri);
            webkit_web_view_load_uri(session->view, uri);
        } else if (session->online) {
            message("SWE1", "Only HTTPS URLs without credentials are supported");
        }
        break;
    }
    case 6:
        if (session->online && webkit_web_view_can_go_back(session->view))
            webkit_web_view_go_back(session->view);
        break;
    case 7:
        if (session->online && webkit_web_view_can_go_forward(session->view))
            webkit_web_view_go_forward(session->view);
        break;
    default:
        break;
    }
    if (event)
        wpe_view_event(session->surface, event);
    return G_SOURCE_CONTINUE;
}

int main(int argc, char **argv)
{
    const gboolean online = argc == 4 && !strcmp(argv[3], "--online");
    if ((argc != 3 && !online) || getuid() != 65534 || geteuid() != 65534 || getgid() != 65534)
        return 2;
    if (online && g_getenv("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS"))
        return 2;
    long width = strtol(argv[1], NULL, 10), height = strtol(argv[2], NULL, 10);
    if (width < 1 || width > 540 || height < 1 || height > 1200)
        return 2;
    g_autoptr(GError) error = NULL;
    g_autoptr(WPEDisplay) display = wpe_display_headless_new();
    if (!wpe_display_connect(display, &error)) {
        fprintf(stderr, "WebKit display: %s\n", error->message);
        return 3;
    }
    g_autoptr(WebKitNetworkSession) network = webkit_network_session_new_ephemeral();
    webkit_network_session_set_tls_errors_policy(network, WEBKIT_TLS_ERRORS_POLICY_FAIL);
    g_autoptr(WebKitWebView) view = g_object_new(WEBKIT_TYPE_WEB_VIEW, "display", display, "network-session", network, NULL);
    WPEView *surface = webkit_web_view_get_wpe_view(view);
    if (!surface)
        return 4;
    g_autoptr(GMainLoop) loop = g_main_loop_new(NULL, FALSE);
    g_autofree guint8 *frame = g_malloc((gsize)width * height * 4u);
    g_autofree guint8 *previous = g_malloc((gsize)width * height * 4u);
    Session session = { .view = view, .surface = surface, .loop = loop, .width = width,
        .height = height, .frame = frame, .previous = previous, .online = online };
    wpe_view_resized(surface, width, height);
    wpe_view_map(surface);
    wpe_view_focus_in(surface);
    g_signal_connect(view, "load-changed", G_CALLBACK(loaded), &session);
    g_signal_connect(view, "load-failed", G_CALLBACK(failed), &session);
    g_signal_connect(view, "decide-policy", G_CALLBACK(navigation), &session);
    g_signal_connect(view, "permission-request", G_CALLBACK(permission), &session);
    g_signal_connect(network, "download-started", G_CALLBACK(download), &session);
    g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), &session);
    g_unix_fd_add(STDIN_FILENO, G_IO_IN | G_IO_HUP | G_IO_ERR, input, &session);
    g_timeout_add(125, snapshot, &session);
    g_timeout_add_seconds(30, timeout, &session);
    if (online)
        webkit_web_view_load_html(view, "<!doctype html><meta name=viewport content='width=device-width'><body style='font:20px sans-serif;color:#234;margin:24px'>Skyward WebView</body>", NULL);
    else
        load_page(view);
    g_main_loop_run(loop);
    return session.status;
}
