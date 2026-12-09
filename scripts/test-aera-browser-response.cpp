#include "response_policy.hpp"

using recovery_ui2::web::BrowserResponseAction;
using recovery_ui2::web::ResponseAction;

int main() {
  constexpr auto url = "https://example.test/releases/file";
  constexpr auto binary = "application/octet-stream";
  constexpr auto unchanged = ResponseAction::kDefault;
  constexpr auto download = ResponseAction::kDownload;
  constexpr auto http_error = ResponseAction::kHttpError;

  static_assert(BrowserResponseAction(true, 200, url, "application/vnd.android.package-archive", false) == download);
  static_assert(BrowserResponseAction(true, 200, url, "application/zip", false) == download);
  static_assert(BrowserResponseAction(true, 200, url, "application/vnd.rar", false) == download);
  static_assert(BrowserResponseAction(true, 200, url, binary, false) == download);
  static_assert(BrowserResponseAction(true, 200, url, " Application/X-7z-Compressed ; charset=binary", false) == download);
  static_assert(BrowserResponseAction(true, 200, url, "image/tiff", false) == download);
  static_assert(BrowserResponseAction(true, 200, url, "application/pdf", true) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "video/mp4", true) == unchanged);
  static_assert(BrowserResponseAction(true, 200, "https://example.test/file.apk?sig=1", "text/html", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, "https://example.test/?file=x.apk", "", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "text/plain", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "application/xhtml+xml", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "image/svg+xml", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "application/json", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "application/problem+json", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "application/javascript", false) == unchanged);
  static_assert(BrowserResponseAction(true, 200, url, "application/", false) == unchanged);
  static_assert(BrowserResponseAction(false, 200, url, binary, false) == unchanged);
  static_assert(BrowserResponseAction(false, 403, url, binary, false) == unchanged);
  static_assert(BrowserResponseAction(true, 206, url, binary, false) == unchanged);
  static_assert(BrowserResponseAction(true, 302, url, binary, false) == unchanged);
  static_assert(BrowserResponseAction(true, 403, url, binary, false) == http_error);
  static_assert(BrowserResponseAction(true, 503, url, "text/html", true) == http_error);
  static_assert(BrowserResponseAction(true, 200, "file:///sdcard/local.zip", binary, false) == unchanged);
}
