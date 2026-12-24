use super::{Pages, settings};
use crate::recovery_cli::{Setting, parse_switch};
use anyhow::{Result, ensure};
use clap::ValueEnum;
use skyward_ui::Surface;
use std::path::Path;

impl Pages<'_> {
    pub(super) fn cli_settings(&mut self, key: Option<Setting>, value: Option<&str>, now: u64) -> Result<String> {
        let current = self.app.settings();
        let Some(key) = key else {
            ensure!(value.is_none(), "specify a setting name");
            return Ok(Setting::value_variants().iter().copied()
                .filter(|key| key.available(&self.app.state))
                .map(|key| format!("{}={}", key.name(), key.read(&current, &self.app.state)))
                .collect::<Vec<_>>().join("\n"));
        };
        ensure!(key.available(&self.app.state), "{} is unavailable on this device", key.name());
        let Some(value) = value else {
            return Ok(key.read(&current, &self.app.state));
        };
        ensure!(!self.settings_busy() && self.decryptor.is_none() && self.leave_at.is_none()
            && !self.layout_restart_required, "finish the active recovery operation before changing settings");
        let raphael = self.cfg.device.codename == "raphael";
        match key {
            Setting::Wallpaper | Setting::Splash => {
                let image = if value == "default" {
                    None
                } else {
                    let path = Path::new(value);
                    ensure!(path.is_absolute(), "the picture path must be absolute");
                    Some(settings::read_picture(path, self.surface.size())?)
                };
                if key == Setting::Wallpaper {
                    let applied = settings::set_wallpaper(image)?;
                    self.app.wallpaper_applied(Ok(applied), now);
                } else {
                    let applied = settings::set_splash(raphael, image.as_ref())?;
                    self.app.splash_applied(Ok(applied), now);
                }
            }
            Setting::UsbTransfer | Setting::WifiTransfer => {
                let on = parse_switch(value)?;
                ensure!(!on || self.can_offer_storage(), "internal storage must be available for file transfer");
                if key == Setting::UsbTransfer {
                    if on != self.app.state.file_transfer {
                        self.app.state.file_transfer = on;
                        self.defer_twrp_usb();
                    }
                } else {
                    ensure!(!on || self.app.state.wlan_ip().is_some(), "connect to WLAN first");
                    self.app.state.wifi_transfer = on;
                    self.sync_wifi_transfer(now);
                    ensure!(!on || self.wifi_transfer.is_some(), "Wi-Fi file transfer did not start");
                }
                self.app.refresh();
            }
            _ => {
                let mut changed = current.clone();
                key.write(&mut changed, value)?;
                if changed != current {
                    settings::write(&changed, raphael)?;
                    if changed.allow_aera_plugins != current.allow_aera_plugins
                        || changed.allow_unofficial_aera_plugins != current.allow_unofficial_aera_plugins
                    {
                        self.aera_catalog = None;
                        self.app.state.aera_catalog = None;
                    }
                    self.app.take_settings(Some(&changed), None);
                    self.keeper.written(changed);
                }
            }
        }
        Ok(format!("{}={}", key.name(), key.read(&self.app.settings(), &self.app.state)))
    }
}
