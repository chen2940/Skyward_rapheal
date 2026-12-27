use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use skyward_ui::Lang;
use skyward_ui::app::{MIN_BRIGHTNESS, SCREEN_OFF, Screen, State, TIME_ZONES, listed};
use skyward_ui::settings::Settings;

pub(super) const HELP: &str = "\
Without a key, list settings and their current values. With just a key, read its value.
theme                 light | dark
language              Use a supported locale tag, such as zh-Hans, zh-Hant or en
brightness            2-100 (percent)
screen-timeout        15 | 30 | 60 | 120 | 300 | 600 | 0 (seconds, 0 keeps the screen on)
vibration-intensity,
media-volume          0-100 (percent)
time-zone             system | a time zone offered in Settings, such as Asia/Shanghai
wallpaper, splash     JPEG/PNG path on the device | default
Switches              on | off
USB and Wi-Fi transfer are session settings.";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize, ValueEnum)]
pub(crate) enum Setting {
    Theme,
    Language,
    Brightness,
    ScreenTimeout,
    TouchVibration,
    VibrationIntensity,
    MediaVolume,
    TimeZone,
    Wallpaper,
    Splash,
    UsbTransfer,
    WifiTransfer,
    CheckSignature,
    VerifyInstall,
    AllowLowBattery,
    PreventStockRecovery,
    AutoDisableAvb,
    AllowAeraPlugins,
    AllowUnofficialAeraPlugins,
}

impl Setting {
    pub(crate) fn name(self) -> String {
        self.to_possible_value().expect("each setting has a CLI name").get_name().into()
    }

    pub(crate) fn available(self, state: &State) -> bool {
        match self {
            Self::MediaVolume => state.raphael_layout.is_some(),
            Self::WifiTransfer => state.offers(Screen::WifiTransfer),
            _ => true,
        }
    }

    pub(crate) fn read(self, prefs: &Settings, state: &State) -> String {
        match self {
            Self::Theme => if prefs.dark { "dark" } else { "light" }.into(),
            Self::Language => state.lang.tag().into(),
            Self::Brightness => percent(prefs.brightness),
            Self::ScreenTimeout => prefs.screen_off.to_string(),
            Self::TouchVibration => switch(prefs.vibrate),
            Self::VibrationIntensity => percent(prefs.vibration),
            Self::MediaVolume => percent(prefs.media_volume),
            Self::TimeZone => if prefs.follow_system_time_zone { "system".into() } else { prefs.time_zone.clone() },
            Self::Wallpaper => state.wallpaper.as_ref().map_or("default", |(name, _)| name).into(),
            Self::Splash => state.splash.as_deref().unwrap_or("default").into(),
            Self::UsbTransfer => switch(state.file_transfer_on()),
            Self::WifiTransfer => switch(state.wifi_transfer_on()),
            Self::CheckSignature => switch(prefs.install.check_signature),
            Self::VerifyInstall => switch(prefs.install.verify_install),
            Self::AllowLowBattery => switch(prefs.install.allow_low_battery),
            Self::PreventStockRecovery => switch(prefs.install.prevent_stock_recovery),
            Self::AutoDisableAvb => switch(prefs.install.auto_disable_avb),
            Self::AllowAeraPlugins => switch(prefs.allow_aera_plugins),
            Self::AllowUnofficialAeraPlugins => switch(prefs.allow_unofficial_aera_plugins),
        }
    }

    pub(crate) fn write(self, prefs: &mut Settings, value: &str) -> Result<()> {
        match self {
            Self::Theme => prefs.dark = match value {
                "light" => false,
                "dark" => true,
                _ => bail!("expected light or dark"),
            },
            Self::Language => {
                let lang = Lang::ALL.into_iter().find(|lang| lang.tag().eq_ignore_ascii_case(value))
                    .with_context(|| format!("supported locale tags: {}", Lang::ALL.map(Lang::tag).join(", ")))?;
                prefs.language = Some(lang.tag().into());
                prefs.spoken.clone_from(&prefs.language);
            }
            Self::Brightness => prefs.brightness = level(value, MIN_BRIGHTNESS)?,
            Self::ScreenTimeout => {
                let seconds: u64 = value.parse().context("expected a screen timeout in seconds")?;
                ensure!(SCREEN_OFF.iter().any(|off| off.map_or(0, |ms| ms / 1000) == seconds),
                    "expected 0, 15, 30, 60, 120, 300 or 600 seconds");
                prefs.screen_off = seconds;
            }
            Self::TouchVibration => prefs.vibrate = parse_switch(value)?,
            Self::VibrationIntensity => prefs.vibration = level(value, 0.0)?,
            Self::MediaVolume => prefs.media_volume = level(value, 0.0)?,
            Self::TimeZone => {
                if value != "system" {
                    let zone = listed(value).with_context(|| format!("the Settings page does not offer time zone {value:?}"))?;
                    prefs.time_zone = TIME_ZONES[zone].tz.into();
                }
                prefs.follow_system_time_zone = value == "system";
            }
            Self::CheckSignature => prefs.install.check_signature = parse_switch(value)?,
            Self::VerifyInstall => prefs.install.verify_install = parse_switch(value)?,
            Self::AllowLowBattery => prefs.install.allow_low_battery = parse_switch(value)?,
            Self::PreventStockRecovery => prefs.install.prevent_stock_recovery = parse_switch(value)?,
            Self::AutoDisableAvb => prefs.install.auto_disable_avb = parse_switch(value)?,
            Self::AllowAeraPlugins => {
                prefs.allow_aera_plugins = parse_switch(value)?;
                if !prefs.allow_aera_plugins {
                    prefs.allow_unofficial_aera_plugins = false;
                }
            }
            Self::AllowUnofficialAeraPlugins => {
                let on = parse_switch(value)?;
                ensure!(!on || prefs.allow_aera_plugins, "turn on allow-aera-plugins first");
                prefs.allow_unofficial_aera_plugins = on;
            }
            Self::Wallpaper | Self::Splash | Self::UsbTransfer | Self::WifiTransfer => {
                bail!("{} is applied directly by the recovery service", self.name());
            }
        }
        Ok(())
    }
}

fn percent(level: f32) -> String {
    format!("{:.0}", level * 100.0)
}

fn level(value: &str, min: f32) -> Result<f32> {
    let parsed = f32::from(value.parse::<u8>().context("expected a whole percentage")?) / 100.0;
    ensure!((min..=1.0).contains(&parsed), "expected {:.0} to 100 percent", min * 100.0);
    Ok(parsed)
}

fn switch(on: bool) -> String {
    if on { "on" } else { "off" }.into()
}

pub(crate) fn parse_switch(value: &str) -> Result<bool> {
    match value {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => bail!("expected on or off"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_accept_only_values_the_ui_can_apply() -> Result<()> {
        let mut prefs = Settings::default();
        Setting::Brightness.write(&mut prefs, "2")?;
        Setting::ScreenTimeout.write(&mut prefs, "0")?;
        Setting::TimeZone.write(&mut prefs, "PRC")?;
        Setting::Language.write(&mut prefs, "zh-hant")?;
        let valid = prefs.clone();
        for (key, value) in [
            (Setting::Brightness, "1"),
            (Setting::VibrationIntensity, "101"),
            (Setting::ScreenTimeout, "45"),
            (Setting::TimeZone, "Mars/Olympus"),
            (Setting::Language, "zz"),
            (Setting::CheckSignature, "maybe"),
            (Setting::AllowUnofficialAeraPlugins, "on"),
        ] {
            assert!(key.write(&mut prefs, value).is_err());
            assert_eq!(prefs, valid);
        }
        let mut state = State::default();
        Settings::read(&prefs.text())?.apply(&mut state);
        assert_eq!(state.brightness, MIN_BRIGHTNESS);
        assert_eq!(SCREEN_OFF[state.screen_off], None);
        assert_eq!(TIME_ZONES[state.time_zone].tz, "Asia/Shanghai");
        assert!(!state.follow_system_zone);
        assert_eq!(state.lang, Lang::Hant);
        assert_eq!(Setting::Brightness.read(&prefs, &state), "2");
        assert_eq!(Setting::TouchVibration.read(&prefs, &state), switch(state.vibrate));
        assert!(!Setting::MediaVolume.available(&state));
        Ok(())
    }

    #[test]
    fn disabling_aera_clears_the_unofficial_plugin_setting() -> Result<()> {
        let mut prefs = Settings::default();
        Setting::AllowAeraPlugins.write(&mut prefs, "on")?;
        Setting::AllowUnofficialAeraPlugins.write(&mut prefs, "on")?;
        Setting::AllowAeraPlugins.write(&mut prefs, "off")?;
        Setting::AllowAeraPlugins.write(&mut prefs, "on")?;
        assert!(!prefs.allow_unofficial_aera_plugins);
        Ok(())
    }
}
