use super::{App, Cap, Effect, Layer, Screen, Touch};
use crate::{Theme, geom::Rect, media::Frame, widgets};

#[derive(Clone, Debug, PartialEq)]
pub enum WebInput {
    Click(u32, u32),
    Scroll(u32, u32, i32),
    Key(u32),
    Reload,
    Navigate(String),
    Back,
    Forward,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Browser {
    pub frame: Option<Frame>,
    pub keyboard: bool,
    pub editing: bool,
    pub address: String,
    pub error: Option<String>,
    finger: Option<(f32, f32, bool)>,
}

impl Browser {
    pub fn viewport(theme: &Theme) -> Rect {
        let top = theme.m.content_top + theme.m.dp(116.0);
        Rect::new(0.0, top, theme.m.w as f32, (theme.m.h as f32 - top).max(1.0))
    }

    pub fn extent(theme: &Theme) -> (u32, u32) {
        let viewport = Self::viewport(theme);
        let scale = (540.0 / viewport.w).min(1200.0 / viewport.h).min(1.0);
        ((viewport.w * scale).round().max(1.0) as u32, (viewport.h * scale).round().max(1.0) as u32)
    }
}

impl App {
    pub fn browser_open(&mut self) {
        if self.screen() != Screen::Tools { return; }
        self.state.browser = Some(Browser::default());
        self.open(Screen::Browser);
    }

    pub fn browser_result(&mut self, result: Result<Frame, String>) {
        let Some(browser) = self.state.browser.as_mut() else { return };
        match result {
            Ok(frame) => {
                browser.frame = Some(frame);
            }
            Err(error) => {
                browser.error = Some(error);
                browser.frame = None;
                browser.keyboard = false;
                browser.finger = None;
            }
        }
        self.refresh();
    }

    pub(super) fn browser_keyboard(&mut self) {
        let Some(browser) = self.state.browser.as_mut().filter(|browser| browser.frame.is_some()) else { return };
        browser.keyboard = !browser.keyboard;
        browser.editing = false;
        self.state.layer = Layer::Letters;
        self.refresh();
    }

    pub(super) fn browser_address(&mut self) {
        let Some(browser) = self.state.browser.as_mut().filter(|browser| browser.frame.is_some()) else { return };
        browser.editing = true;
        browser.keyboard = true;
        browser.address.clear();
        self.state.layer = Layer::Letters;
        self.refresh();
    }

    pub fn browser_uri(&mut self, uri: String) {
        if let Some(browser) = self.state.browser.as_mut().filter(|browser| !browser.editing) {
            browser.address = uri;
            browser.error = None;
            self.refresh();
        }
    }

    pub fn browser_notice(&mut self, error: String) {
        if let Some(browser) = self.state.browser.as_mut() {
            browser.error = Some(error);
            self.refresh();
        }
    }

    pub(super) fn browser_typed(&mut self, cap: Cap) -> Vec<Effect> {
        let Some(browser) = self.state.browser.as_mut().filter(|browser| browser.keyboard) else { return Vec::new() };
        if browser.editing {
            match cap {
                Cap::Enter => {
                    let mut address = browser.address.trim().to_owned();
                    if address.is_empty() { return Vec::new(); }
                    if !address.contains("://") { address = format!("https://{address}"); }
                    if !address.starts_with("https://") || address.len() > 2048 {
                        browser.error = Some("Only HTTPS addresses are supported".into());
                        self.refresh();
                        return Vec::new();
                    }
                    browser.address = address.clone();
                    browser.editing = false;
                    browser.keyboard = false;
                    browser.error = None;
                    self.refresh();
                    return vec![Effect::WebInput(WebInput::Navigate(address))];
                }
                Cap::Char(ch) if ch.is_ascii_graphic() && browser.address.len() < 2048 => {
                    browser.address.push(ch);
                    if self.state.layer == Layer::Shifted { self.state.layer = Layer::Letters; }
                }
                Cap::Backspace => { browser.address.pop(); }
                Cap::Shift => self.state.layer = if self.state.layer == Layer::Shifted { Layer::Letters } else { Layer::Shifted },
                Cap::Show(layer) => self.state.layer = layer,
                _ => {}
            }
            self.refresh();
            return Vec::new();
        }
        let key = match cap {
            Cap::Enter => Some(0xff0d),
            Cap::Char(ch) if ch.is_ascii_graphic() => {
                if self.state.layer == Layer::Shifted { self.state.layer = Layer::Letters; }
                Some(ch as u32)
            }
            Cap::Space => Some(32),
            Cap::Backspace => Some(0xff08),
            Cap::Shift => {
                self.state.layer = if self.state.layer == Layer::Shifted { Layer::Letters } else { Layer::Shifted };
                None
            }
            Cap::Show(layer) => { self.state.layer = layer; None }
            _ => None,
        };
        self.refresh();
        key.map_or_else(Vec::new, |key| vec![Effect::WebInput(WebInput::Key(key))])
    }

    pub(super) fn browser_touch(&mut self, event: Touch, theme: &Theme) -> Option<Vec<Effect>> {
        if self.screen() != Screen::Browser { return None; }
        let browser = self.state.browser.as_mut()?;
        if browser.editing { return None; }
        let frame = browser.frame.as_ref()?;
        let viewport = Browser::viewport(theme);
        let (width, height) = frame.size();
        let keyboard_top = theme.m.h as f32 - widgets::keyboard_height(theme);
        let at = |x: f32, y: f32| (
            ((x - viewport.x) * width as f32 / viewport.w).clamp(0.0, (width - 1) as f32) as u32,
            ((y - viewport.y) * height as f32 / viewport.h).clamp(0.0, (height - 1) as f32) as u32,
        );
        match event {
            Touch::Down(x, y) => {
                browser.finger = None;
                let edge = theme.m.dp(20.0);
                if x < edge || x >= theme.m.w as f32 - edge || !viewport.contains(x, y)
                    || browser.keyboard && y >= keyboard_top { return None; }
                browser.finger = Some((x, y, false));
                Some(Vec::new())
            }
            Touch::Move(x, y) => {
                let (last_x, last_y, scrolling) = browser.finger?;
                let delta = y - last_y;
                if !scrolling && delta.abs() <= theme.m.dp(8.0) {
                    if (x - last_x).abs() > theme.m.dp(8.0) { browser.finger = Some((x, y, true)); }
                    return Some(Vec::new());
                }
                let pixels = (delta * height as f32 / viewport.h).clamp(-256.0, 256.0) as i32;
                if pixels == 0 { return Some(Vec::new()); }
                browser.finger = Some((x, y, true));
                let (px, py) = at(x, y);
                Some(vec![Effect::WebInput(WebInput::Scroll(px, py, pixels))])
            }
            Touch::Up => {
                let (x, y, scrolling) = browser.finger.take()?;
                let (px, py) = at(x, y);
                Some(if scrolling { Vec::new() } else { vec![Effect::WebInput(WebInput::Click(px, py))] })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Key, testing::*};

    #[test]
    fn browser_maps_touch_and_closes_session() {
        let mut app = App::new(Screen::Tools, W, H, PPD);
        app.browser_open();
        let theme = app.theme();
        let (width, height) = Browser::extent(&theme);
        let viewport = Browser::viewport(&theme);
        let (x, y) = viewport.centre();
        app.browser_result(Ok(Frame::rgba((width, height), vec![0; (width * height * 4) as usize]).unwrap()));
        assert_eq!(app.browser_touch(Touch::Down(x, y), &theme), Some(vec![]));
        assert_eq!(app.browser_touch(Touch::Up, &theme), Some(vec![Effect::WebInput(WebInput::Click(width / 2, height / 2))]));
        assert_eq!(app.browser_touch(Touch::Down(0.0, y), &theme), None);
        assert_eq!(app.key(Key::Back, 0), vec![Effect::CloseBrowser]);
        assert!(app.state.browser.is_none());
    }

    #[test]
    fn browser_draws_page_pixels_only_in_its_viewport() {
        let mut app = App::new(Screen::Tools, W, H, PPD);
        app.browser_open();
        let viewport = Browser::viewport(&app.theme());
        let (fonts, device) = (fonts(), info());
        app.browser_result(Ok(Frame::rgba((1, 1), vec![18, 52, 86, 255]).unwrap()));
        let (x, y) = viewport.centre();
        let canvas = &app.frame(&fonts, &device).canvas;
        let offset = |y: f32| ((y as u32 * canvas.w + x as u32) * 4) as usize;
        assert_eq!(&canvas.data[offset(y)..offset(y) + 4], &[18, 52, 86, 255]);
        let above = offset(viewport.y - 1.0);
        assert_ne!(&canvas.data[above..above + 4], &[18, 52, 86, 255]);
    }
}
