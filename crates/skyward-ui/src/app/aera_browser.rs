use super::{App, Cap, Effect, Layer, Screen, Touch};
use crate::{Theme, geom::Rect, media::BrowserFrame, widgets};

#[derive(Clone, Debug, PartialEq)]
pub enum WebInput {
    Touch(u32, u32, u32), Key(u32), Navigate(String), Back, Forward, Reload, Zoom(u32), Stop, CancelDownload(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BrowserAction {
    Close, Address, ClearAddress, Keyboard, Back, Forward, Reload, ZoomOut, ZoomIn,
    Manager, Stop, CancelDownload(u32), DownloadPage(usize), BilibiliPlayer,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BrowserDownload {
    Progress(String, u32), Saved(String), Failed(String), Cancelled, Unavailable, Interrupted,
}

impl BrowserDownload {
    pub fn active(&self) -> bool { matches!(self, Self::Progress(..)) }

    pub fn label(&self, lang: crate::Lang) -> String {
        match self {
            Self::Progress(name, percent) => format!("{} {percent}% · {name}", lang.among("下载中", "下載中", "Downloading")),
            Self::Saved(name) => format!("{}: {name}", lang.among("已保存", "已儲存", "Saved")),
            Self::Failed(error) => format!("{}: {error}", lang.among("下载失败", "下載失敗", "Download failed")),
            Self::Cancelled => lang.among("下载已取消", "下載已取消", "Download cancelled").into(),
            Self::Unavailable => lang.among("下载目录不可用，请检查内部存储。", "下載目錄無法使用，請檢查內部儲存空間。", "Download folder unavailable. Check internal storage.").into(),
            Self::Interrupted => lang.among("浏览器退出，下载中断", "瀏覽器退出，下載中斷", "Browser exited; download interrupted").into(),
        }
    }
}

pub const DEFAULT_ZOOM: u32 = 90;
pub const MIN_ZOOM: u32 = 50;
pub const MAX_ZOOM: u32 = 200;
const ZOOM_STEP: u32 = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AeraBrowser {
    pub frame: Option<BrowserFrame>,
    pub stopped: bool,
    pub address: String,
    pub notice: String,
    pub download_status: String,
    pub downloads: Vec<(u32, BrowserDownload)>,
    pub page_progress: Option<(bool, u32)>,
    pub manager: bool,
    pub download_page: usize,
    pub keyboard: bool,
    pub draft: Option<String>,
    pub zoom: u32,
    finger: Option<(u32, u32)>,
}

impl AeraBrowser {
    pub(crate) fn bilibili_player(&self) -> Option<String> {
        if self.stopped || self.frame.is_none() { return None; }
        bilibili_player_url(&self.address)
    }

    pub fn toolbar(theme: &Theme) -> Rect {
        let metrics = theme.m;
        let top = (metrics.status_cy + metrics.status_px + metrics.dp(2.0)).ceil();
        Rect::new(0.0, top, metrics.w as f32, metrics.dp(38.0))
    }

    pub fn address_row(&self, theme: &Theme) -> Rect {
        Self::address_row_at(theme, self.keyboard)
    }

    fn address_row_at(theme: &Theme, keyboard: bool) -> Rect {
        let metrics = theme.m;
        let bottom = metrics.h as f32 - if keyboard { widgets::keyboard_height(theme) } else { 0.0 };
        let height = metrics.dp(38.0);
        Rect::new(0.0, (bottom - metrics.dp(4.0) - height).round(), metrics.w as f32, height)
    }

    pub fn footer_top(&self, theme: &Theme) -> f32 {
        let lines = self.footer_statuses().count() as f32;
        self.address_row(theme).y - theme.m.dp(4.0 + 20.0 * lines)
    }

    pub(crate) fn footer_statuses(&self) -> impl Iterator<Item = &str> {
        [self.download_status.as_str(), self.notice.as_str()]
            .into_iter().filter(|text| !text.is_empty())
    }

    pub fn viewport(&self, theme: &Theme) -> Rect {
        let toolbar = Self::toolbar(theme);
        let top = (toolbar.y + toolbar.h + theme.m.dp(4.0)).ceil();
        let bottom = Self::address_row_at(theme, false).y - theme.m.dp(4.0);
        let height = (bottom - top).max(1.0);
        let width = theme.m.w as f32;
        let scale = (width / 360.0).min(height / 700.0);
        Rect::new((width - 360.0 * scale) / 2.0, top, 360.0 * scale, 700.0 * scale)
    }

    pub fn visible_viewport(&self, theme: &Theme) -> Rect {
        let mut viewport = self.viewport(theme);
        viewport.h = viewport.h.min((self.footer_top(theme) - viewport.y).max(0.0));
        viewport
    }
}

fn bilibili_player_url(url: &str) -> Option<String> {
    let url = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = url.split_once('/')?;
    if !["www.bilibili.com", "m.bilibili.com", "bilibili.com"].iter().any(|name| host.eq_ignore_ascii_case(name)) {
        return None;
    }
    let path = path.split('#').next()?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let id = path.strip_prefix("video/")?.trim_end_matches('/');
    let (key, id) = if let Some(suffix) = id.strip_prefix("BV").filter(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric())) {
        ("bvid", format!("BV{suffix}"))
    } else if let Some(aid) = id.strip_prefix("av").and_then(|s| s.parse::<u64>().ok()).filter(|&id| id != 0) {
        ("aid", aid.to_string())
    } else { return None; };
    let page = query.split('&').filter_map(|field| field.split_once('=')).find(|(name, _)| *name == "p")
        .and_then(|(_, value)| value.parse::<u32>().ok()).filter(|&p| p != 0).unwrap_or(1);
    Some(format!("https://player.bilibili.com/player.html?{key}={id}&page={page}&autoplay=0"))
}

impl App {
    pub fn begin_aera_browser(&mut self, notice: String) {
        if self.screen() != Screen::Aera { return; }
        self.state.aera_browser = Some(AeraBrowser { notice, zoom: DEFAULT_ZOOM, ..Default::default() });
        self.refresh();
    }

    pub fn aera_browser_update(&mut self, frame: Option<BrowserFrame>, uri: Option<String>, notice: Option<String>, keyboard: Option<bool>) {
        let Some(browser) = self.state.aera_browser.as_mut() else { return; };
        let mut pixels_damage = None;
        let mut chrome_changed = false;
        if let Some(frame) = frame {
            match &browser.frame {
                Some(previous) if !browser.manager => {
                    if frame.size() == previous.size() {
                        pixels_damage = frame.changed_area(previous);
                    } else {
                        chrome_changed = true;
                    }
                }
                None => {
                    chrome_changed = true;
                    if notice.is_none() { browser.notice.clear(); }
                }
                _ => (),
            }
            browser.frame = Some(frame);
        }
        if let Some(uri) = uri.filter(|uri| *uri != browser.address) {
            browser.address = uri;
            chrome_changed |= browser.draft.is_none();
        }
        if let Some(notice) = notice.filter(|notice| *notice != browser.notice) {
            browser.notice = notice;
            chrome_changed = true;
        }
        if let Some(keyboard) = keyboard.filter(|show| !browser.manager && browser.draft.is_none() && *show != browser.keyboard) {
            browser.keyboard = keyboard;
            chrome_changed = true;
        }
        if chrome_changed {
            self.refresh();
        } else if let Some(damage) = pixels_damage {
            self.layer = None;
            self.aera_pixels_damage = Some(if self.aera_pixels_dirty {
                self.aera_pixels_damage.map_or(damage, |pending| pending.union(damage))
            } else {
                damage
            });
            self.aera_pixels_dirty = true;
        }
    }

    pub fn aera_browser_progress(&mut self, loading: bool, progress: u32) {
        let Some(browser) = self.state.aera_browser.as_mut() else { return; };
        if browser.page_progress.replace((loading, progress)) != Some((loading, progress)) && browser.manager { self.refresh(); }
    }

    pub fn aera_browser_downloads(&mut self, events: Vec<(u32, BrowserDownload)>) {
        let lang = self.state.lang;
        let Some(browser) = self.state.aera_browser.as_mut() else { return; };
        let mut latest = None;
        for (id, status) in events {
            if let Some((_, previous)) = browser.downloads.iter_mut().find(|(number, _)| *number == id) {
                if !previous.active() || *previous == status { continue; }
                *previous = status.clone();
            } else {
                if browser.downloads.len() >= 64 {
                    if let Some(index) = browser.downloads.iter().rposition(|(_, status)| !status.active()) {
                        browser.downloads.remove(index);
                    } else { continue; }
                }
                browser.downloads.insert(0, (id, status.clone()));
            }
            if !status.active() || latest.as_ref().is_none_or(BrowserDownload::active) { latest = Some(status); }
        }
        if let Some(status) = latest {
            let label = status.label(lang);
            if browser.manager || label != browser.download_status {
                browser.download_status = label;
                self.refresh();
            }
        }
    }

    pub fn aera_viewport_damage(&self, now: u64) -> Option<Rect> {
        if self.dirty || self.knob.is_some() || self.slider.is_some() || !self.aera_pixels_dirty || self.screen() != Screen::Aera
            || self.wake_locked || self.turn.is_some() || self.morph.is_some()
            || self.toast.is_some() || self.cue.is_some() || matches!(self.drag, super::Drag::Edge { .. })
            || self.charging.as_ref().is_some_and(|charge| charge.shown.level(now) > 0.0)
            || self.curtain.level(now) < 1.0
            || !self.shown.as_ref().is_some_and(|view| view.offset == 0.0)
        {
            return None;
        }
        let browser = self.state.aera_browser.as_ref()?;
        if browser.manager { return None; }
        let pixels = self.aera_pixels_damage?;
        let (width, height) = browser.frame.as_ref()?.size();
        let theme = self.theme();
        let bounds = browser.viewport(&theme);
        let visible = browser.visible_viewport(&theme);
        let (sx, sy) = (bounds.w / width as f32, bounds.h / height as f32);
        // Include a destination pixel of slack for centre-based sampling and rounding.
        let left = (bounds.x + pixels.x * sx - 1.0).floor().max(visible.x.round());
        let top = (bounds.y + pixels.y * sy - 1.0).floor().max(visible.y.round());
        let right = (bounds.x + (pixels.x + pixels.w) * sx + 1.0).ceil().min((visible.x + visible.w).round());
        let bottom = (bounds.y + (pixels.y + pixels.h) * sy + 1.0).ceil().min((visible.y + visible.h).round());
        let damage = Rect::new(left, top, right - left, bottom - top);
        if damage.w > 0.0 && damage.h > 0.0 { Some(damage) }
        else { (visible.w > 0.0 && visible.h > 0.0).then_some(visible) }
    }

    pub fn paint_aera_viewport_damage(&self, canvas: &mut crate::Canvas, damage: Rect) {
        let browser = self.state.aera_browser.as_ref().expect("browser viewport damage");
        let pixels = browser.frame.as_ref().expect("browser damage has pixels");
        pixels.draw(canvas, browser.viewport(&self.theme()), damage);
    }

    pub fn aera_pixels_pending(&self) -> bool { self.aera_pixels_dirty }

    pub fn end_aera_browser(&mut self, notice: String) {
        let Some(browser) = self.state.aera_browser.as_mut() else { return; };
        browser.stopped = true;
        browser.notice = notice;
        browser.frame = None;
        browser.draft = None;
        browser.finger = None;
        browser.keyboard = false;
        browser.page_progress = None;
        browser.zoom = DEFAULT_ZOOM;
        for (_, status) in &mut browser.downloads {
            if status.active() { *status = BrowserDownload::Interrupted; }
        }
        if let Some((_, status)) = browser.downloads.first() { browser.download_status = status.label(self.state.lang); }
        self.aera_pixels_dirty = false;
        self.refresh();
    }

    pub fn restart_aera_browser(&mut self, notice: String) {
        let Some(browser) = self.state.aera_browser.as_mut() else { return; };
        browser.stopped = false;
        browser.notice = notice;
        browser.downloads.clear();
        browser.download_status.clear();
        browser.download_page = 0;
        self.refresh();
    }

    pub(super) fn aera_browser_action(&mut self, action: BrowserAction) -> Vec<Effect> {
        let Some(browser) = self.state.aera_browser.as_mut() else { return Vec::new(); };
        match action {
            BrowserAction::Manager => {
                browser.manager = !browser.manager;
                browser.draft = None;
                browser.keyboard = false;
                browser.download_page = 0;
                self.aera_pixels_dirty = false;
                let release = browser.finger.take().map(|(x, y)| Effect::WebInput(WebInput::Touch(8, x, y)));
                self.refresh();
                return release.into_iter().collect();
            }
            BrowserAction::DownloadPage(page) if browser.manager => {
                browser.download_page = page;
                self.refresh();
                return Vec::new();
            }
            BrowserAction::Stop if browser.manager && !browser.stopped && browser.page_progress.is_some_and(|(loading, _)| loading) => {
                browser.page_progress = None;
                browser.notice = self.state.lang.among("已请求停止加载", "已請求停止載入", "Stop requested").into();
                self.refresh();
                return vec![Effect::WebInput(WebInput::Stop)];
            }
            BrowserAction::CancelDownload(id) if browser.manager && !browser.stopped && browser.downloads.iter()
                .any(|(number, status)| *number == id && status.active()) => return vec![Effect::WebInput(WebInput::CancelDownload(id))],
            BrowserAction::BilibiliPlayer if browser.manager => {
                let Some(uri) = browser.bilibili_player() else { return Vec::new(); };
                browser.manager = false;
                browser.notice.clear();
                self.refresh();
                return vec![Effect::WebInput(WebInput::Navigate(uri))];
            }
            BrowserAction::DownloadPage(_) | BrowserAction::Stop | BrowserAction::CancelDownload(_) | BrowserAction::BilibiliPlayer => return Vec::new(),
            _ if browser.manager => return Vec::new(),
            _ => (),
        }
        if browser.stopped && action == BrowserAction::Reload {
            let address = browser.address.trim();
            let address = (!address.is_empty() && !address.starts_with("aera://")).then(|| address.to_owned());
            return vec![Effect::RetryAeraBrowser(address)];
        }
        if browser.frame.is_none() { return Vec::new(); }
        let input = match action {
            BrowserAction::Manager | BrowserAction::DownloadPage(_) | BrowserAction::Stop | BrowserAction::CancelDownload(_) | BrowserAction::BilibiliPlayer => unreachable!(),
            BrowserAction::Close => return Vec::new(),
            BrowserAction::Back => WebInput::Back,
            BrowserAction::Forward => WebInput::Forward,
            BrowserAction::Reload => {
                if !browser.notice.is_empty() {
                    browser.notice.clear();
                    self.refresh();
                }
                WebInput::Reload
            }
            BrowserAction::Address | BrowserAction::ClearAddress | BrowserAction::Keyboard => {
                match action {
                    BrowserAction::Address => { browser.draft.get_or_insert_with(|| browser.address.clone()); browser.keyboard = true; }
                    BrowserAction::ClearAddress => { browser.draft = Some(String::new()); browser.keyboard = true; }
                    _ if browser.draft.take().is_some() => browser.keyboard = false,
                    _ => browser.keyboard = !browser.keyboard,
                }
                self.state.layer = Layer::Letters;
                self.refresh();
                return Vec::new();
            }
            BrowserAction::ZoomOut | BrowserAction::ZoomIn => {
                let previous = browser.zoom;
                browser.zoom = if action == BrowserAction::ZoomOut { browser.zoom.saturating_sub(ZOOM_STEP) } else { browser.zoom + ZOOM_STEP }
                    .clamp(MIN_ZOOM, MAX_ZOOM);
                if previous == browser.zoom { return Vec::new(); }
                let zoom = browser.zoom;
                self.refresh();
                WebInput::Zoom(zoom)
            }
        };
        vec![Effect::WebInput(input)]
    }

    pub(super) fn aera_browser_type(&mut self, cap: Cap) -> Vec<Effect> {
        let Some(browser) = self.state.aera_browser.as_mut().filter(|browser| browser.keyboard) else { return Vec::new(); };
        let mut input = None;
        match cap {
            Cap::Shift => self.state.layer = if self.state.layer == Layer::Shifted { Layer::Letters } else { Layer::Shifted },
            Cap::Show(layer) => self.state.layer = layer,
            Cap::Char(ch) if ch.is_ascii_graphic() => {
                let ch = if self.state.layer == Layer::Shifted { self.state.layer = Layer::Letters; ch.to_ascii_uppercase() } else { ch };
                if let Some(draft) = &mut browser.draft {
                    if draft.len() < 2040 { draft.push(ch); }
                } else { input = Some(WebInput::Key(ch as u32)); }
            }
            Cap::Backspace => if let Some(draft) = &mut browser.draft { draft.pop(); } else { input = Some(WebInput::Key(8)); },
            Cap::Space if browser.draft.is_none() => input = Some(WebInput::Key(32)),
            Cap::Enter => {
                if let Some(draft) = &browser.draft {
                    if !draft.trim().is_empty() {
                        browser.address = browser.draft.take().unwrap();
                        browser.keyboard = false;
                        browser.notice.clear();
                        input = Some(WebInput::Navigate(browser.address.clone()));
                    }
                } else { input = Some(WebInput::Key(13)); }
            }
            _ => (),
        }
        self.refresh();
        input.into_iter().map(Effect::WebInput).collect()
    }

    pub(super) fn aera_browser_touch(&mut self, event: Touch, theme: &Theme) -> Option<Vec<Effect>> {
        if self.screen() != Screen::Aera { return None; }
        let browser = self.state.aera_browser.as_mut()?;
        let frame = browser.frame.as_ref()?;
        if browser.manager || browser.draft.is_some() || frame.size() != (1080, 2100) { return None; }
        let viewport = browser.viewport(theme);
        let visible = browser.visible_viewport(theme);
        let at = |x: f32, y: f32| (
            ((x - viewport.x) * 360.0 / viewport.w).clamp(0.0, 359.0) as u32,
            ((y - viewport.y) * 700.0 / viewport.h).clamp(0.0, 699.0) as u32,
        );
        let (kind, (x, y)) = match event {
            Touch::Down(x, y) if visible.contains(x, y) && x >= theme.m.dp(20.0) && x < theme.m.w as f32 - theme.m.dp(20.0) => {
                let pos = at(x, y);
                browser.finger = Some(pos);
                (6, pos)
            }
            Touch::Move(x, y) if browser.finger.is_some() => {
                let pos = at(x, y);
                if browser.finger == Some(pos) { return Some(Vec::new()); }
                browser.finger = Some(pos);
                (7, pos)
            }
            Touch::Up => (8, browser.finger.take()?),
            _ => return None,
        };
        Some(vec![Effect::WebInput(WebInput::Touch(kind, x, y))])
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn download_status_remains_visible_alongside_a_page_error() {
        let browser = super::AeraBrowser {
            notice: "Could not load frame".into(),
            download_status: "Saved: sample.zip".into(),
            ..Default::default()
        };
        assert_eq!(browser.footer_statuses().collect::<Vec<_>>(), ["Saved: sample.zip", "Could not load frame"]);
    }

    use super::*;
    use crate::app::{Action, Key, testing::{H, PPD, W, tap}};

    fn running_browser() -> App {
        let mut app = App::new(Screen::AeraCatalog, W, H, PPD);
        app.open_aera(crate::app::AeraPage { title: "AERA Browser".into(), ..Default::default() });
        app.begin_aera_browser(String::new());
        let frame = BrowserFrame::bgrx((1, 1), vec![0, 0, 0, 255]).unwrap();
        app.aera_browser_update(Some(frame), Some("https://example.org".into()), None, None);
        app
    }

    #[test]
    fn manager_keeps_tasks_separate_and_routes_stop_and_cancel() {
        let mut app = running_browser();
        let (fonts, info) = (super::super::testing::fonts(), super::super::testing::info());
        app.aera_browser_progress(true, 45);
        app.aera_browser_downloads(vec![
            (7, BrowserDownload::Progress("app.apk".into(), 12)),
            (8, BrowserDownload::Saved("done.zip".into())),
        ]);
        assert!(tap(&mut app, &fonts, &info, Action::Browser(BrowserAction::Manager)).is_empty());
        assert_eq!(tap(&mut app, &fonts, &info, Action::Browser(BrowserAction::Stop)), vec![Effect::WebInput(WebInput::Stop)]);
        assert_eq!(tap(&mut app, &fonts, &info, Action::Browser(BrowserAction::CancelDownload(7))),
            vec![Effect::WebInput(WebInput::CancelDownload(7))]);
        app.aera_browser_downloads(vec![(7, BrowserDownload::Cancelled), (7, BrowserDownload::Progress("old".into(), 22))]);
        let state = app.state.aera_browser.as_ref().unwrap();
        assert_eq!(state.downloads, vec![(8, BrowserDownload::Saved("done.zip".into())), (7, BrowserDownload::Cancelled)]);
        assert!(!app.frame(&fonts, &info).hits.iter().any(|hit| matches!(hit.action, Action::Browser(BrowserAction::CancelDownload(_)))));
        assert!(app.key(Key::Back, 20).is_empty());
        assert!(!app.state.aera_browser.as_ref().unwrap().manager);
    }

    #[test]
    fn manager_owns_viewport_and_suppresses_frame_only_redraws() {
        let mut app = running_browser();
        let frame = BrowserFrame::bgrx((1080, 2100), vec![0; 1080 * 2100 * 4]).unwrap();
        app.aera_browser_update(Some(frame.clone()), None, None, None);
        let theme = app.theme();
        let (x, y) = app.state.aera_browser.as_ref().unwrap().viewport(&theme).centre();
        assert!(app.aera_browser_touch(Touch::Down(x, y), &theme).is_some());
        assert!(matches!(app.aera_browser_action(BrowserAction::Manager).as_slice(),
            [Effect::WebInput(WebInput::Touch(8, _, _))]));
        assert_eq!(app.aera_browser_touch(Touch::Down(x, y), &theme), None);
        app.aera_browser_update(Some(frame), None, None, Some(true));
        assert!(!app.aera_pixels_pending());
        assert!(!app.state.aera_browser.as_ref().unwrap().keyboard);
    }

    #[test]
    fn address_keeps_an_independent_draft_and_submits_on_go() {
        let mut app = running_browser();
        assert!(app.aera_browser_action(BrowserAction::Address).is_empty());
        app.aera_browser_update(None, Some("https://redirect.example".into()), None, Some(false));
        assert_eq!(app.state.aera_browser.as_ref().unwrap().draft.as_deref(), Some("https://example.org"));
        assert!(app.aera_browser_action(BrowserAction::ClearAddress).is_empty());
        assert!(app.aera_browser_type(Cap::Enter).is_empty());
        for letter in "example.net".chars() { assert!(app.aera_browser_type(Cap::Char(letter)).is_empty()); }
        assert_eq!(app.aera_browser_type(Cap::Enter), vec![Effect::WebInput(WebInput::Navigate("example.net".into()))]);
        assert!(!app.state.aera_browser.as_ref().unwrap().keyboard);
    }

    #[test]
    fn keyboard_clips_without_rescaling_and_back_can_still_exit() {
        let mut app = running_browser();
        let theme = app.theme();
        let viewport = app.state.aera_browser.as_ref().unwrap().viewport(&theme);
        let bottom_row = app.state.aera_browser.as_ref().unwrap().address_row(&theme);
        assert!(app.aera_browser_action(BrowserAction::Address).is_empty());
        let browser = app.state.aera_browser.as_ref().unwrap();
        let raised_row = browser.address_row(&theme);
        assert_eq!(browser.viewport(&theme), viewport);
        assert!(browser.visible_viewport(&theme).h < viewport.h);
        assert!((bottom_row.y - raised_row.y - widgets::keyboard_height(&theme)).abs() <= 1.0);
        assert!(browser.visible_viewport(&theme).y + browser.visible_viewport(&theme).h <= raised_row.y);
        assert!(app.key(Key::Back, 10).is_empty());
        assert_eq!(app.screen(), Screen::Aera);
        assert_eq!(app.key(Key::Back, 20), vec![Effect::CloseAera]);
    }

    #[test]
    fn compact_chrome_opens_address_and_exits_even_with_keyboard_visible() {
        let mut app = running_browser();
        let (fonts, info) = (super::super::testing::fonts(), super::super::testing::info());
        let frame = app.frame(&fonts, &info);
        assert!(!frame.header && !frame.back && frame.title.is_empty());
        let close = frame.hits.iter().find(|hit| hit.action == Action::Browser(BrowserAction::Close)).unwrap().rect;
        assert!(close.y < widgets::bar_bottom(&app.theme()));
        assert!(tap(&mut app, &fonts, &info, Action::Browser(BrowserAction::Address)).is_empty());
        assert!(app.state.aera_browser.as_ref().unwrap().keyboard);
        assert_eq!(tap(&mut app, &fonts, &info, Action::Browser(BrowserAction::Close)), vec![Effect::CloseAera]);
        assert_eq!(app.screen(), Screen::AeraCatalog);
    }

    #[test]
    fn raphael_layout_uses_most_of_the_panel_and_keeps_web_touch_coordinates() {
        let theme = Theme::light(1080, 2340, 440.0 / 160.0);
        let mut app = App::new(Screen::AeraCatalog, 1080, 2340, 440.0 / 160.0);
        app.open_aera(crate::app::AeraPage { title: "AERA Browser".into(), ..Default::default() });
        app.begin_aera_browser(String::new());
        let frame = BrowserFrame::bgrx((1080, 2100), vec![0; 1080 * 2100 * 4]).unwrap();
        app.aera_browser_update(Some(frame), None, None, None);
        let browser = app.state.aera_browser.as_ref().unwrap();
        let viewport = browser.viewport(&theme);
        assert!(viewport.w >= 0.93 * theme.m.w as f32 && viewport.h >= 0.83 * theme.m.h as f32);
        assert!((viewport.w / viewport.h - 360.0 / 700.0).abs() < 0.001);
        let (mid_x, mid_y) = viewport.centre();
        assert_eq!(app.aera_browser_touch(Touch::Down(mid_x, mid_y), &theme),
            Some(vec![Effect::WebInput(WebInput::Touch(6, 180, 350))]));
        assert_eq!(app.aera_browser_touch(Touch::Up, &theme),
            Some(vec![Effect::WebInput(WebInput::Touch(8, 180, 350))]));
        app.aera_browser_update(None, None, None, Some(true));
        assert_eq!(app.aera_browser_touch(Touch::Down(mid_x, mid_y), &theme),
            Some(vec![Effect::WebInput(WebInput::Touch(6, 180, 350))]));
        app.aera_browser_touch(Touch::Up, &theme);
        let footer = app.state.aera_browser.as_ref().unwrap().address_row(&theme);
        let (footer_x, footer_y) = footer.centre();
        assert_eq!(app.aera_browser_touch(Touch::Down(footer_x, footer_y), &theme), None);
    }

    #[test]
    fn pixel_updates_keep_the_toolbar_and_compose_the_new_viewport() {
        let mut app = running_browser();
        let (fonts, info) = (super::super::testing::fonts(), super::super::testing::info());
        let mut canvas = crate::Canvas::new(W, H);
        app.compose(&mut canvas, &fonts, &info, "12:00", 5000);
        let page = app.frame.as_ref().unwrap().canvas.data.as_ptr();
        let (x, y) = app.state.aera_browser.as_ref().unwrap().viewport(&app.theme()).centre();
        let pixel = ((y as usize * W as usize) + x as usize) * 4;
        assert_eq!(&canvas.data[pixel..pixel + 4], &[0, 0, 0, 255]);
        app.take_dirty();
        app.aera_browser_update(Some(BrowserFrame::bgrx((1, 1), vec![13, 22, 35, 0]).unwrap()),
            Some("https://example.org".into()), None, Some(false));
        assert_eq!(app.frame.as_ref().unwrap().canvas.data.as_ptr(), page);
        let damage = app.aera_viewport_damage(5016).expect("only viewport changed");
        assert!(app.take_dirty());
        app.paint_aera_viewport_damage(&mut canvas, damage);
        assert_eq!(&canvas.data[pixel..pixel + 4], &[35, 22, 13, 255]);
        let mut full = crate::Canvas::new(W, H);
        app.compose(&mut full, &fonts, &info, "12:00", 5016);
        assert!(canvas.data == full.data, "viewport composition matches a full redraw");
        app.aera_browser_update(None, None, Some("Connection failed".into()), None);
        assert!(app.frame.is_none());
        assert!(app.aera_viewport_damage(5032).is_none());
    }

    #[test]
    fn moving_video_damage_matches_full_composition_and_identical_frames_do_not_repaint() {
        let mut app = running_browser();
        let (fonts, info) = (super::super::testing::fonts(), super::super::testing::info());
        let size = (257, 191);
        let mut pixels = vec![0; (size.0 * size.1 * 4) as usize];
        let frame = |pixels: &[u8]| Some(BrowserFrame::bgrx(size, pixels.to_vec()).unwrap());
        app.aera_browser_update(frame(&pixels), None, None, None);
        let mut partial = crate::Canvas::new(W, H);
        app.compose(&mut partial, &fonts, &info, "12:00", 5000);
        app.take_dirty();

        app.aera_browser_update(frame(&pixels), None, None, None);
        assert!(!app.take_dirty());
        // Two frames arrive before paint. The last update must not lose the
        // first one's damage, including the short block at the right edge.
        for (x, y) in [(256, 21), (87, 75)] {
            let offset = ((y * size.0 + x) * 4) as usize;
            pixels[offset..offset + 4].copy_from_slice(&[40, 100, 250, 0]);
            app.aera_browser_update(frame(&pixels), None, None, None);
        }
        let damage = app.aera_viewport_damage(5016).unwrap();
        let visible = app.state.aera_browser.as_ref().unwrap().visible_viewport(&app.theme());
        assert!(damage.w < visible.w && damage.h < visible.h);
        assert!(app.take_dirty());
        app.paint_aera_viewport_damage(&mut partial, damage);
        let mut full = crate::Canvas::new(W, H);
        app.compose(&mut full, &fonts, &info, "12:00", 5016);
        assert!(partial.data == full.data);
    }

    #[test]
    fn zoom_is_adjustable_and_bounded() {
        let mut app = running_browser();
        assert_eq!(app.state.aera_browser.as_ref().unwrap().zoom, 90);
        for zoom in (DEFAULT_ZOOM + ZOOM_STEP..=MAX_ZOOM).step_by(ZOOM_STEP as usize) {
            assert_eq!(app.aera_browser_action(BrowserAction::ZoomIn), vec![Effect::WebInput(WebInput::Zoom(zoom))]);
        }
        assert!(app.aera_browser_action(BrowserAction::ZoomIn).is_empty());
        for zoom in (MIN_ZOOM..MAX_ZOOM).step_by(ZOOM_STEP as usize).rev() {
            assert_eq!(app.aera_browser_action(BrowserAction::ZoomOut), vec![Effect::WebInput(WebInput::Zoom(zoom))]);
        }
        assert!(app.aera_browser_action(BrowserAction::ZoomOut).is_empty());
    }

    #[test]
    fn stopped_browser_retains_address_and_can_only_retry_explicitly() {
        let mut app = running_browser();
        app.aera_browser_action(BrowserAction::Address);
        app.end_aera_browser("The web process stopped.".into());
        let browser = app.state.aera_browser.as_ref().unwrap();
        assert!(browser.stopped && browser.frame.is_none() && browser.draft.is_none() && !browser.keyboard);
        assert_eq!(browser.address, "https://example.org");
        assert!(app.aera_browser_action(BrowserAction::Back).is_empty());
        assert_eq!(app.aera_browser_action(BrowserAction::Reload),
            vec![Effect::RetryAeraBrowser(Some("https://example.org".into()))]);
        app.restart_aera_browser("Starting…".into());
        assert_eq!(app.state.aera_browser.as_ref().unwrap().address, "https://example.org");
        assert!(app.aera_browser_action(BrowserAction::Reload).is_empty());
    }
}
