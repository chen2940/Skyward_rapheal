use crate::app::{
    Action, BackupAt, BackupEnd, BackupJob, BOOT_TARGET_FOLDER, CalcKey, ClashChoice, ClockAction, ClockTab, Confirm, Damage, Data, Dock, EraseStop, Field, FileKind, FileLocation,
    FileOp, FileTask, Fold, Folder, Frame, FsAction, FsChoice, FsRow, HeroArt, Hit, Install, JobEnd, Keys, Place, Region, Rows,
    Screen, SkywardCheck, SkywardEnd, SkywardJob, SkywardStage, Slider, Source, State, Switch, Target, UsbDrive, UsbLink, Wipe,
    ADDABLE, BACKUP_PARTS, DATA_PART, DATA_PARTITION, EFS_PART, FASTBOOT_CHOICES, MEDIA_PART, SCREEN_OFF, SYSTEM_PART, TIME_ZONES, UTC, installs, listed,
};
use crate::canvas::Canvas;
use crate::app::{ArchiveAction, ChoiceMenu, FileSort, GPT_CAPACITIES, LineTarget, MULTI_ANDROID_CAPACITIES, MULTI_ANDROID_SYSTEM_SIZES, MULTI_ANDROID_VENDOR_SIZES, Popup, PopupScroll, SystemKernel, multi_android_folder};
use crate::color::{over, Rgba};
use crate::editor;
use crate::files;
use crate::fmt::{self, Verb};
use crate::font::Fonts;
use crate::geom::Rect;
use crate::lang::{same, Lang, Text};
use crate::search;
use crate::term::{self, Term};
use crate::texts;
use crate::theme::Theme;
use crate::icons::{self, Icon};
use crate::widgets::{self, Caption, Detail, Fact, Outline, Row, Spec, Tone, Trail};
use skyward_info::{DeviceInfo, VERSION};
use skyward_install::{Outcome, Refusal, Stage};
use skyward_net::download::Progress;
use skyward_net::github::UpdateChannel;
use skyward_net::supplicant::Security;
use skyward_net::wlan::{Bands, Network, Power, Stage as Joining};
use std::path::Path;

// The colours the stock Settings fills its icons' tiles with, the same in
// light and dark mode.
const BLUE: Rgba = Rgba::rgb(0x34, 0x82, 0xff);
const GREEN: Rgba = Rgba::rgb(0x1d, 0xcd, 0x3a);
const PURPLE: Rgba = Rgba::rgb(0x77, 0x67, 0xf9);
const SLATE: Rgba = Rgba::rgb(0x8c, 0x9d, 0xb0);
const ORANGE: Rgba = Rgba::rgb(0xff, 0x69, 0x00);
const RED: Rgba = Rgba::rgb(0xfa, 0x38, 0x2e);

/// What every page draws from: style, typefaces, the device readings, and
/// what the pages hold, from the choices made on them to where the data
/// partition stands.
pub struct Ctx<'a> {
    pub t: &'a Theme,
    pub f: &'a Fonts,
    pub info: &'a DeviceInfo,
    pub state: &'a State,
    /// The shell the terminal page shows, once one has started.
    pub term: Option<&'a Term>,
    /// The part of the page to draw; all of it if none is given. The page
    /// is laid out whole either way.
    pub band: Option<Band>,
}

/// Rows `rows` of a page, and of them the columns `cols`, each from the
/// first to one past the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Band {
    pub rows: (u32, u32),
    pub cols: (u32, u32),
}

pub fn render(screen: Screen, cx: &Ctx) -> Frame {
    let mut frame = match screen {
        Screen::Decrypt => decrypt(cx),
        Screen::Home => home(cx),
        Screen::Tools => tools(cx),
        Screen::Aera => aera(cx),
        Screen::AeraSettings => aera_settings(cx),
        Screen::InstallSettings => install_settings(cx),
        Screen::Clock => clock(cx),
        Screen::Calculator => calculator(cx),
        Screen::FilePlaces => file_places(cx),
        Screen::Settings => settings(cx),
        Screen::Wallpaper => wallpaper(cx),
        Screen::WifiTransfer => wifi_transfer(cx),
        Screen::Reboot => reboot(cx),
        Screen::BootSwitch => boot_switch(cx),
        Screen::BootProfiles => boot_profiles(cx),
        Screen::Wipe | Screen::OtherWipe => wipe(cx, screen),
        Screen::WipePartition => filesystem(cx, true),
        Screen::Mount => mount(cx),
        Screen::Install => install(cx),
        Screen::MultiAndroidSource => multi_android_source(cx),
        Screen::MultiAndroidPlan => multi_android_plan(cx),
        Screen::MultiAndroidGroup(id) => multi_android_group(cx, id),
        Screen::MultiAndroidLabel(_) => multi_android_label(cx),
        Screen::MultiAndroidWork => multi_android_work(cx),
        Screen::Choose(place) => choose(cx, place),
        Screen::Installing => installing(cx),
        Screen::About => about(cx),
        Screen::PartitionLayout => partition_layout(cx),
        Screen::PartitionSizes => partition_sizes(cx),
        Screen::Specs => specs(cx),
        Screen::Search => search(cx),
        Screen::Backup => backup(cx),
        Screen::BackupImages => backup_images(cx),
        Screen::Restore => restore(cx),
        Screen::RestoreBackup => restore_backup(cx),
        Screen::BackupJob => backup_job(cx),
        Screen::BackupPassword => backup_password(cx, true),
        Screen::RestorePassword => backup_password(cx, false),
        Screen::Advanced => advanced(cx),
        Screen::GptRestore => gpt_restore(cx),
        Screen::Files => files(cx),
        Screen::Media => media(cx),
        Screen::FileInfo => file_info(cx),
        Screen::Permissions => permissions(cx),
        Screen::Editor => editor(cx),
        Screen::Terminal => terminal(cx),
        Screen::Avb if cx.state.raphael_security => avb(cx),
        Screen::RecoveryProtect => recovery_protect(cx),
        Screen::Selinux if cx.state.raphael_security => selinux(cx),
        Screen::Relabel if cx.state.offers(Screen::Relabel) => relabel(cx),
        Screen::Filesystems => filesystems(cx),
        Screen::Filesystem => filesystem(cx, false),
        Screen::PartWork => part_work(cx),
        Screen::TimeZone => time_zone(cx),
        Screen::Logs => logs(cx),
        Screen::SkywardUpdate => skyward_update(cx),
        Screen::License => license(cx),
        Screen::FontLicense => font_license(cx),
        Screen::Avb | Screen::Selinux | Screen::Relabel => home(cx),
        Screen::Fastboot => fastboot(cx),
        Screen::Erase => erase(cx),
        Screen::CantStart => cant_start(cx),
        Screen::Unhandled => unhandled(cx),
        Screen::Rename => entry_name(cx, false),
        Screen::CreateFolder => entry_name(cx, true),
        Screen::Clash => clash(cx),
        Screen::FileJob => file_job(cx),
        Screen::Wlan => wlan(cx),
        Screen::Root | Screen::RootProvider(_) => root_management(screen, cx),
        Screen::RootModules | Screen::RootModule => root_modules(screen, cx),
        Screen::WlanPassword => wlan_password(cx),
        Screen::WlanNetwork => wlan_network(cx),
        Screen::WlanAdd => wlan_add(cx),
        Screen::WlanSaved => wlan_saved(cx),
    };
    frame.popup = popup(screen, cx);
    frame
}

pub(crate) fn popup(screen: Screen, cx: &Ctx) -> Option<Popup> {
    match cx.state.popup_dismiss(screen)? {
        Action::CloseChoices => cx.state.choice_menu.map(|menu| choice_popup(cx, menu)),
        Action::CloseFileMenu => Some(file_menu(cx)),
        Action::CloseAutoPatchMenu => Some(auto_patch_menu(cx)),
        _ => None,
    }
}

fn choice_popup(cx: &Ctx, menu: ChoiceMenu) -> Popup {
    let (state, lang) = (cx.state, cx.state.lang);
    match menu {
        crate::app::ChoiceMenu::LayoutTarget => {
            let rows = [
                (lang.pick(crate::texts::ext::STATIC_PARTS), Some(Action::LayoutTarget(false)), state.layout_target.or(state.raphael_layout) == Some(false)),
                (lang.pick(crate::texts::ext::DYNAMIC_PARTS), Some(Action::LayoutTarget(true)), state.layout_target.or(state.raphael_layout) == Some(true)),
            ];
            options_menu(cx, &[&rows], Some(lang.pick(crate::texts::ext::LAYOUT_AFTER)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::ScreenOff => {
            let rows: Vec<_> = SCREEN_OFF.iter().enumerate().map(|(index, &value)|
                (fmt::screen_off(lang, value).to_owned(), Some(Action::ScreenOff(index)), state.screen_off == index)).collect();
            owned_options_menu(cx, &rows, Some(lang.pick(crate::texts::page::SCREEN_TIMEOUT)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::Reboot => {
            let rows: Vec<_> = REBOOT_TARGETS.iter().enumerate().map(|(index, &(title, subtitle))| {
                let label = subtitle.map_or_else(|| lang.pick(title).to_owned(), |subtitle| format!("{} · {}", lang.pick(title), lang.pick(subtitle)));
                (label, Some(Action::RebootTarget(index)), state.reboot == index)
            }).collect();
            owned_options_menu(cx, &rows, Some(lang.pick(texts::reboot::TO)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::Language => {
            let rows: Vec<_> = Lang::ALL.iter().map(|&value| (value.name(), Some(Action::Language(value)), value == lang)).collect();
            options_menu(cx, &[&rows], Some(lang.pick(crate::texts::page::LANGUAGE)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::SkywardChannel => {
            let rows = UpdateChannel::ALL.map(|channel| {
                (skyward_channel_name(lang, channel), Some(Action::SkywardChannel(channel)), state.skyward_channel == channel)
            });
            options_menu(cx, &[&rows], Some(skyward_channel_title(lang)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::GptRestore => {
            let automatic = lang.among("自动识别", "自動辨識", "Automatic");
            let mut rows = vec![(automatic.to_owned(), Some(Action::GptCapacity(None)), state.gpt_capacity.is_none())];
            rows.extend(GPT_CAPACITIES.iter().map(|&value| {
                (format!("{value} GB"), Some(Action::GptCapacity(Some(value))), state.gpt_capacity == Some(value))
            }));
            owned_options_menu(cx, &rows, Some(lang.among("还原分区表", "還原分割區表", "Restore partition table")), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::BootTarget => {
            let rows: Vec<_> = state.boot_catalog.profiles.iter().enumerate().map(|(index, profile)|
                (profile.name.clone(), Some(Action::BootTarget(index)), state.boot_target == Some(index))).collect();
            owned_options_menu(cx, &rows, Some(lang.pick(crate::texts::ext::TARGET_OS)), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::LayoutSize(partition) => {
            if partition >= 3 {
                return options_menu(cx, &[&[]], None, Action::CloseChoices);
            }
            let Some(sizes) = &state.layout_sizes else { return options_menu(cx, &[&[]], None, Action::CloseChoices) };
            let Some(selected) = state.selected_layout_sizes() else { return options_menu(cx, &[&[]], None, Action::CloseChoices) };
            let mut values: Vec<_> = sizes.available.iter().map(|target| target[partition]).collect();
            values.sort_unstable();
            values.dedup();
            let rows: Vec<_> = values.into_iter().map(|bytes| {
                let label = layout_size(bytes);
                (label, Some(Action::LayoutSize(partition, bytes)), bytes == selected[partition])
            }).collect();
            owned_options_menu(cx, &rows, Some(["System", "Vendor", "CUST"][partition]), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::MultiAndroidBacking(index) => {
            let sizes = if index == 0 { MULTI_ANDROID_SYSTEM_SIZES } else { MULTI_ANDROID_VENDOR_SIZES };
            let selected = state.multi_android.options.backing.get(index).copied().flatten().map(|bytes| bytes >> 30);
            let rows: Vec<_> = sizes.iter().map(|&gib| {
                (multi_android_backing_label(lang, gib), Some(Action::MultiAndroidBacking(index, gib)), gib == selected)
            }).collect();
            owned_options_menu(cx, &rows, Some(["System", "Vendor"][index.min(1)]), Action::CloseChoices)
        }
        crate::app::ChoiceMenu::TimeZone(region) => {
            let mut zones: Vec<usize> = (0..TIME_ZONES.len()).filter(|&at| TIME_ZONES[at].region == Some(region)).collect();
            zones.sort_by_key(|&at| fmt::utc_offset_seconds(state.now, fmt::rules(at)));
            let selected = state.zone_listed();
            let rows: Vec<_> = zones.iter().map(|&at| {
                let label = format!("{} · {}", lang.pick(TIME_ZONES[at].name), lang.pick(TIME_ZONES[at].cities));
                (label, Some(Action::TimeZone(at)), selected == Some(at))
            }).collect();
            owned_options_menu(cx, &rows, Some(lang.pick(region.name())), Action::CloseChoices)
        }
    }
}

fn owned_options_menu(cx: &Ctx, rows: &[(String, Option<Action>, bool)], title: Option<&str>, dismiss: Action) -> Popup {
    let borrowed: Vec<_> = rows.iter().map(|(label, action, selected)| (label.as_str(), *action, *selected)).collect();
    options_menu(cx, &[borrowed.as_slice()], title, dismiss)
}

/// Label and colour of each swipe-to-confirm control: the filesystem
/// page's as `s` says what it is to do.
pub fn confirm_label(which: Confirm, s: &State) -> (&'static str, bool) {
    use texts::confirm;
    if which == Confirm::SwitchLayout {
        if s.layout_size_target.is_some() {
            return (s.lang.pick(crate::texts::ext::SWIPE_REPARTITION), true);
        }
        return (s.lang.pick(crate::texts::ext::SWIPE_SWITCH_FORMAT), true);
    }
    let (label, danger) = match which {
        Confirm::Filesystem => match s.fs_action {
            FsAction::Repair => (confirm::REPAIR, true),
            FsAction::Remake(_) => (confirm::CHANGE, true),
        },
        Confirm::Reboot => (confirm::REBOOT, false),
        Confirm::PatchBoot => return (s.lang.pick(crate::texts::ext::SWIPE_PATCH_BOOT), true),
        Confirm::RestoreBoot => return (s.lang.pick(crate::texts::ext::SWIPE_RESTORE_BOOT), true),
        Confirm::RemoveRootModule => return (s.lang.pick(crate::texts::ext::SWIPE_CONFIRM_REMOVE), true),
        Confirm::BootSwitch => (confirm::SWITCH_AND_REBOOT, true),
        Confirm::MultiAndroidInstall => return (s.lang.among("确认安装副系统", "確認安裝副系統", "Confirm secondary installation"), true),
        Confirm::MultiAndroidManage(false) => return (s.lang.among("滑动以切换并重启", "滑動以切換並重新啟動", "Slide to switch and restart"), true),
        Confirm::MultiAndroidManage(true) => return (s.lang.among("滑动以删除副系统及其数据", "滑動以刪除副系統及其資料", "Slide to delete the secondary system and its data"), true),
        Confirm::MultiAndroidUpdate => return (s.lang.among("更新副系统", "更新副系統", "Update secondary system"), true),
        Confirm::MultiAndroidFirmware => return (s.lang.among("滑动写入固件", "滑動寫入韌體", "Swipe to write firmware"), true),
        Confirm::SwitchLayout => unreachable!(),
        Confirm::RestoreGpt => return (s.lang.among("滑动还原分区表", "滑動還原分割區表", "Swipe to restore partition table"), true),
        Confirm::DisableAvb => return (s.lang.among("滑动关闭 AVB", "滑動關閉 AVB", "Swipe to disable AVB"), true),
        Confirm::RunRecoveryProtect => return (s.lang.among("滑动立即执行保护", "滑動立即執行保護", "Swipe to apply protection now"), true),
        Confirm::SetSelinux(true) => return (s.lang.among("滑动切换为强制", "滑動切換為強制", "Swipe to set Enforcing"), false),
        Confirm::SetSelinux(false) => return (s.lang.among("滑动切换为宽容", "滑動切換為寬容", "Swipe to set Permissive"), true),
        Confirm::Wipe | Confirm::PostInstallWipe => (confirm::WIPE, true),
        Confirm::Flash => (confirm::FLASH, true),
        Confirm::Backup => (confirm::BACK_UP, false),
        Confirm::Restore => (confirm::RESTORE, true),
        Confirm::FactoryReset => (confirm::FACTORY_RESET, true),
        Confirm::DeleteEntry | Confirm::DeleteBackup => (confirm::DELETE, true),
        Confirm::RunScript => (confirm::INSTALL, true),
        Confirm::Relabel => (confirm::FIX, true),
    };
    (s.lang.pick(label), danger)
}

/// The home page's large title.
pub const HOME_TITLE: &str = "Skyward";
const TOOLS_TITLE: Text = ["工具软件", "工具軟件", "Tools", "Araçlar", "Инструменты", "Інструменти", "Herramientas", "Ferramentas", "Alat", "Công cụ", "Werkzeuge", "Outils", "Strumenti", "Narzędzia", "ツール"];
const CLOCK_TITLE: Text = ["时钟", "時鐘", "Clock", "Saat", "Часы", "Годинник", "Reloj", "Relógio", "Jam", "Đồng hồ", "Uhr", "Horloge", "Orologio", "Zegar", "時計"];
const CALCULATOR_TITLE: Text = ["计算器", "計算機", "Calculator", "Hesap makinesi", "Калькулятор", "Калькулятор", "Calculadora", "Calculadora", "Kalkulator", "Máy tính", "Rechner", "Calculatrice", "Calcolatrice", "Kalkulator", "電卓"];

/// Where the phone can restart to, and what is said under the name of one
/// that wants it.
const REBOOT_TARGETS: [(Text, Option<Text>); 6] = [
    (texts::reboot::target::SYSTEM, None),
    (texts::reboot::target::RECOVERY, None),
    (same("Fastboot"), Some(texts::reboot::target::FASTBOOT_NOTE)),
    (same("Bootloader"), None),
    (same("EDL"), Some(texts::reboot::target::EDL_NOTE)),
    (texts::reboot::target::POWER_OFF, None),
];

/// A canvas for a page `h` tall in the colour `bg`, holding the rows `cx`
/// asks to be drawn.
fn sheet(cx: &Ctx, h: u32, bg: Rgba) -> Canvas {
    let w = cx.t.m.w;
    let Band { rows, cols } = cx.band.unwrap_or(Band { rows: (0, h), cols: (0, w) });
    Canvas::band(w, h, rows.0..rows.1, cols.0..cols.1, bg)
}

fn page(cx: &Ctx) -> Canvas {
    sheet(cx, cx.t.m.h, cx.t.pal.bg)
}

/// A canvas tall enough for a scrolling page; [`fit`] trims it to the content.
fn long_page(cx: &Ctx) -> Canvas {
    sheet(cx, cx.t.m.h * 3, cx.t.pal.bg)
}

/// How tall a long page whose content ends at `bottom` is: to the bottom
/// margin after it, and never shorter than one screen.
fn fitted(t: &Theme, bottom: f32) -> u32 {
    ((bottom + t.m.margin * 2.0).ceil() as u32).max(t.m.h)
}

/// Trim a long page to its content plus the bottom margin, and never shorter
/// than one screen.
fn fit(c: Canvas, t: &Theme, bottom: f32) -> Canvas {
    c.crop_height(fitted(t, bottom))
}

fn hits(rects: &[Rect], actions: &[Action]) -> Vec<Hit> {
    rects.iter().zip(actions).map(|(&rect, &action)| Hit { rect, action }).collect()
}

/// Recovery home, laid out like the Settings root: title, search, a device
/// card, then grouped entries. The status bar carries the readings: the
/// partition layout, the data partition's lock and the battery's temperature.
pub fn home(cx: &Ctx) -> Frame {
    let (t, f, i, l) = (cx.t, cx.f, cx.info, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    // The search bar is left room on the page and drawn over it, folding
    // away as the page scrolls up.
    let bar = Rect::new(t.m.margin, t.m.content_top, t.m.w as f32 - t.m.margin * 2.0, t.m.search_h);
    let mut y = bar.y + bar.h + t.m.after_search;
    let cards_top = y;
    let fold = Fold { bar, hint: l.pick(texts::search::HINT), span: cards_top - bar.y };
    out.push(Hit { rect: bar, action: Action::Open(Screen::Search) });

    let sub = match &i.os_display_version {
        Some(v) => format!("{} · {v}", i.codename),
        None => i.codename.clone(),
    };
    // Under the phone's name the card holds only what asks for something to
    // be done: a battery too low to install on, an update waiting to merge,
    // and a restart into the slot the system does not run from now.
    let low = if cx.state.allow_low_battery {
        None
    } else {
        match i.battery.as_ref().and_then(skyward_install::battery_refusal) {
            Some(Refusal::Battery { level, charging }) => Some(fmt::battery_low(l, level, charging)),
            _ => None,
        }
    };
    let mut rows = Vec::new();
    let mut opens = Vec::new();
    if let Some((title, note)) = &low {
        rows.push(Row::new(title).icon(RED, Icon::Battery).subtitle(note).trail(Trail::None));
        opens.push(None);
    }
    let card = widgets::device_card(&mut c, t, f, y, model_label(l, i), &sub, &rows);
    out.push(Hit { rect: card.rows[0], action: Action::Open(Screen::About) });
    out.extend(card.rows[1..].iter().zip(&opens).filter_map(|(&rect, open)| open.map(|action| Hit { rect, action })));
    y = card.bottom + t.m.card_gap;
    // On a phone whose WLAN the recovery brings up, the WLAN comes first
    // under the device, as on the stock settings home; with it, where the
    // phone can hold a second system, the two systems.
    let mut rows = Vec::new();
    let mut opens = Vec::new();
    if let Some(w) = &cx.state.wlan {
        rows.push(Row::new(l.pick(texts::page::WLAN)).icon(BLUE, Icon::Wlan).trail(Trail::Value(fmt::wlan_value(l, w))));
        opens.push(Action::Open(Screen::Wlan));
    }
    if cx.state.raphael_boot_switch {
        rows.push(Row::new("Root").icon(PURPLE, Icon::Shield));
        opens.push(Action::Open(Screen::Root));
    }
    if !rows.is_empty() {
        let first = widgets::list(&mut c, t, f, y, &rows);
        out.extend(hits(&first.rows, &opens));
        y = first.bottom + t.m.card_gap;
    }
    let tools = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::page::INSTALL)).icon(GREEN, Icon::Install),
        Row::new(l.pick(texts::page::BACKUP)).icon(BLUE, Icon::Backup),
        Row::new(l.pick(texts::page::RESTORE)).icon(PURPLE, Icon::Restore),
        Row::new(l.pick(texts::page::MOUNT)).icon(SLATE, Icon::Mount),
    ]);
    out.extend(hits(&tools.rows, &[
        Action::Open(Screen::Install),
        Action::Open(Screen::Backup),
        Action::Open(Screen::Restore),
        Action::Open(Screen::Mount),
    ]));
    y = tools.bottom + t.m.card_gap;
    let target = l.pick(REBOOT_TARGETS[cx.state.reboot].0);
    let system = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::page::WIPE)).icon(RED, Icon::Wipe),
        Row::new(l.pick(texts::page::ADVANCED)).icon(SLATE, Icon::More),
        Row::new(l.pick(TOOLS_TITLE)).icon(BLUE, Icon::Clock),
        Row::new(l.pick(texts::page::SETTINGS)).icon(SLATE, Icon::Gear),
        Row::new(l.pick(texts::page::REBOOT)).icon(ORANGE, Icon::Power).trail(Trail::Value(target)),
    ]);
    out.extend(hits(&system.rows, &[
        Action::Open(Screen::Wipe),
        Action::Open(Screen::Advanced),
        Action::Open(Screen::Tools),
        Action::Open(Screen::Settings),
        Action::Open(Screen::Reboot),
    ]));
    // However little it holds, the page scrolls far enough to fold its bar
    // away.
    let height = fitted(t, system.bottom).max(t.m.h + fold.span.ceil() as u32);
    Frame { back: false, fold: Some(fold), ..Frame::new(t, c.crop_height(height), out, HOME_TITLE, cards_top) }
}

pub fn tools(cx: &Ctx) -> Frame {
    let theme = cx.t;
    let mut measure = Canvas::band(theme.m.w, theme.m.h, 0..0, 0..0, theme.pal.bg);
    let (bottom, _) = draw_tools(cx, &mut measure);
    let mut canvas = sheet(cx, fitted(theme, bottom), theme.pal.bg);
    let (_, hits) = draw_tools(cx, &mut canvas);
    let title = cx.state.lang.pick(TOOLS_TITLE);
    let button = (cx.state.allow_aera_plugins && cx.state.data.storage_open())
        .then_some((widgets::Glyph::Refresh, Action::ScanAera));
    Frame { button, ..Frame::new(theme, canvas, hits, title, theme.m.content_top) }
}

fn draw_tools(cx: &Ctx, canvas: &mut Canvas) -> (f32, Vec<Hit>) {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let mut rows = Vec::new();
    let mut actions = Vec::new();
    if cx.state.raphael_layout.is_some() {
        rows.push(
            Row::new(lang.among("手电筒", "手電筒", "Flashlight"))
                .icon(ORANGE, Icon::Flashlight)
                .trail(Trail::Switch(cx.state.torch_on)),
        );
        actions.push(Action::ToggleTorch);
    }
    rows.extend([
        Row::new(lang.pick(CLOCK_TITLE)).icon(ORANGE, Icon::Clock),
        Row::new(lang.pick(CALCULATOR_TITLE)).icon(BLUE, Icon::More),
        Row::new(lang.pick(texts::page::FILES)).icon(BLUE, Icon::Folder),
    ]);
    actions.extend([Action::Open(Screen::Clock), Action::Open(Screen::Calculator), Action::Open(Screen::FilePlaces)]);
    let list = widgets::list(canvas, theme, fonts, theme.m.content_top, &rows);
    let mut out = hits(&list.rows, &actions);
    let group_top = widgets::section(canvas, theme, fonts, list.bottom, aera_title(lang));
    let (bottom, plugin_hits) = draw_aera_catalog(cx, canvas, group_top);
    out.extend(plugin_hits);
    (bottom, out)
}

fn aera_title(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::AERA_PLUGINS)
}

fn aera_risk(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::AERA_ROOT_WARNING)
}

fn draw_aera_catalog(cx: &Ctx, canvas: &mut Canvas, top: f32) -> (f32, Vec<Hit>) {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    if !cx.state.allow_aera_plugins {
        let bottom = widgets::paragraph(canvas, theme, fonts, top, lang.pick(crate::texts::ext::AERA_DISABLED));
        let list = widgets::list(canvas, theme, fonts, bottom + theme.m.card_gap, &[
            Row::new(lang.pick(crate::texts::ext::AERA_SETTINGS)),
        ]);
        return (list.bottom, hits(&list.rows, &[Action::Open(Screen::AeraSettings)]));
    }
    let mut bottom = widgets::paragraph(canvas, theme, fonts, top, lang.pick(crate::texts::ext::AERA_PLACE_HINT));
    let mut out = Vec::new();
    if let Some(saved) = &cx.state.aera_font_selection {
        let name = cx.state.aera_font.as_deref().unwrap_or(&saved.filename);
        let list = widgets::list(canvas, theme, fonts, bottom + theme.m.card_gap, &[
            Row::new(lang.pick(crate::texts::ext::RESTORE_DEFAULT_FONT)).subtitle(name),
        ]);
        out.extend(hits(&list.rows, &[Action::ResetAeraFont]));
        bottom = list.bottom;
    }
    if !cx.state.data.storage_open() {
        bottom = widgets::paragraph(canvas, theme, fonts, bottom, lang.pick(crate::texts::ext::UNLOCK_MOUNT_STORAGE));
        return (bottom, out);
    }

    bottom += theme.m.card_gap;
    match &cx.state.aera_catalog {
        Some(Ok(catalog)) => {
            if catalog.plugins.is_empty() {
                bottom = widgets::paragraph(canvas, theme, fonts, bottom, lang.pick(crate::texts::ext::AERA_NO_PLUGINS));
            }
            if catalog.rejected > 0 {
                let label = lang.pick(crate::texts::ext::AERA_SKIPPED_PREFIX);
                let mut text = format!("{label}{}", catalog.rejected);
                if catalog.rejected_unsigned > 0 && !cx.state.allow_unofficial_aera_plugins {
                    let hint = lang.among(
                        "（其中未签名包需在「AERA 插件设置」中允许非官方插件）",
                        "（其中未簽章套件需在「AERA 外掛設定」中允許非官方外掛）",
                        " (enable Unofficial plugins in AERA Settings for unsigned packages)",
                    );
                    text.push_str(hint);
                }
                bottom = widgets::paragraph(canvas, theme, fonts, bottom, &text);
            }
            if catalog.truncated {
                bottom = widgets::paragraph(canvas, theme, fonts, bottom, lang.pick(crate::texts::ext::AERA_SCAN_LIMIT));
            }
            if !catalog.plugins.is_empty() {
                let bg_tag = lang.among("后台", "背景", "BG");
                let rows: Vec<_> = catalog.plugins.iter().map(|entry| {
                    let running = entry.background || cx.state.aera_background.iter().any(|id| id == &entry.id);
                    let mut row = Row::new(&entry.name).subtitle(&entry.details)
                        .trail(if entry.launchable { Trail::Arrow } else { Trail::None });
                    if running {
                        row = row.tag(bg_tag);
                    }
                    row
                }).collect();
                let list = widgets::list(canvas, theme, fonts, bottom, &rows);
                out.extend(list.rows.into_iter().zip(&catalog.plugins).enumerate()
                    .filter(|(_, (_, entry))| entry.launchable)
                    .map(|(index, (rect, _))| Hit { rect, action: Action::SelectAera(index) }));
                bottom = list.bottom;
            }
        }
        Some(Err(error)) => bottom = widgets::paragraph(canvas, theme, fonts, bottom, error),
        None => (),
    }
    (bottom, out)
}

fn aera(cx: &Ctx) -> Frame {
    if let Some(browser) = &cx.state.aera_browser { return aera_browser(cx, browser); }
    if let Some(plugin) = &cx.state.aera {
        if let Some(editor) = &plugin.text_editor {
            return aera_text_editor(cx, plugin, editor);
        }
        if let Some(picker) = &plugin.file_picker {
            return aera_file_picker(cx, picker);
        }
        if let Some(op) = &plugin.pending_operation {
            return aera_operation_prompt(cx, plugin, op);
        }
    }
    let theme = cx.t;
    let mut measure = Canvas::band(theme.m.w, theme.m.h, 0..0, 0..0, theme.pal.bg);
    let (bottom, _) = draw_aera(cx, &mut measure);
    let mut canvas = sheet(cx, fitted(theme, bottom), theme.pal.bg);
    let (_, hits) = draw_aera(cx, &mut canvas);
    let title = cx.state.aera.as_ref()
        .filter(|page| !page.title.is_empty())
        .map_or_else(|| "AERA".into(), |page| std::borrow::Cow::Owned(page.title.clone()));
    Frame::new(theme, canvas, hits, title, theme.m.content_top)
}

fn aera_browser(cx: &Ctx, browser: &crate::app::AeraBrowser) -> Frame {
    use crate::app::{AERA_BROWSER_MAX_ZOOM, AERA_BROWSER_MIN_ZOOM, AeraBrowser, BrowserAction};
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let metrics = &theme.m;
    if browser.retro_fullscreen() {
        let bg = Rgba::rgb(0, 0, 0);
        let canvas = sheet(cx, metrics.h, bg);
        return Frame { back: false, header: false, bg, ..Frame::new(theme, canvas, Vec::new(), "", 0.0) };
    }
    let toolbar = AeraBrowser::toolbar(theme);
    let top = toolbar.y + toolbar.h + metrics.dp(4.0);
    let mut canvas = page(cx);
    let mut actions = Vec::new();
    let mut caret = None;
    let mut edit_lines = Vec::new();
    let running = browser.frame.is_some();
    let gap = metrics.dp(5.0);
    let inset = metrics.dp(8.0);
    let size = metrics.dp(42.0).min((toolbar.w - 2.0 * inset - 6.0 * gap) / 7.0);
    let (zoom_down, zoom_up) = (browser.zoom > AERA_BROWSER_MIN_ZOOM, browser.zoom < AERA_BROWSER_MAX_ZOOM);
    let controls = [
        ("×", BrowserAction::Close, true), ("‹", BrowserAction::Back, running),
        ("›", BrowserAction::Forward, running), ("R", BrowserAction::Reload, running),
        ("−", BrowserAction::ZoomOut, zoom_down), ("+", BrowserAction::ZoomIn, zoom_up),
        (lang.pick(crate::texts::ext::TASKS), BrowserAction::Manager, true),
    ];
    for (index, (label, action, enabled)) in controls.into_iter().enumerate() {
        if browser.retro && action != BrowserAction::Close { continue; }
        if (!running || browser.manager) && !matches!(action, BrowserAction::Close | BrowserAction::Manager) { continue; }
        let x = if index < 4 { inset + index as f32 * (size + gap) }
            else { toolbar.w - inset - (7 - index) as f32 * size - (6 - index) as f32 * gap };
        let rect = Rect::new(x, toolbar.y, size, toolbar.h);
        let (centre_x, centre_y) = rect.centre();
        canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, metrics.dp(9.0), theme.pal.card);
        let manager = action == BrowserAction::Manager;
        let ink = if manager && (browser.manager || browser.downloads.iter().any(|(_, status)| status.active())) { theme.pal.accent }
            else if enabled { theme.pal.text } else { theme.pal.placeholder };
        canvas.text_center_in(&fonts.heading, label, centre_x, centre_y, metrics.dp(if manager { 12.0 } else { 19.0 }), ink, rect.w);
        if enabled { actions.push(Hit { rect, action: Action::Browser(action) }); }
    }
    if browser.retro {
        canvas.text_vc(&fonts.heading, "RetroArch", inset + size + gap, toolbar.y + toolbar.h / 2.0,
            metrics.dp(16.0), theme.pal.text, Some(toolbar.w - 2.0 * inset - size - gap));
        if !browser.notice.is_empty() {
            widgets::paragraph(&mut canvas, theme, fonts, top, &browser.notice);
        }
        return Frame { back: false, header: false, ..Frame::new(theme, canvas, actions, "", top) };
    }
    if browser.manager {
        aera_load_manager(cx, browser, &mut canvas, &mut actions, top);
        return Frame { back: false, header: false, ..Frame::new(theme, canvas, actions, "", top) };
    }
    if browser.frame.is_some() {
        let row = browser.address_row(theme);
        let key_size = metrics.dp(44.0);
        let key = Rect::new(row.w - inset - key_size, row.y, key_size, row.h);
        let field = widgets::address_field(&mut canvas, theme, fonts, Rect::new(inset, row.y, key.x - gap - inset, row.h),
            &browser.address, browser.draft.as_ref(),
            lang.pick(crate::texts::ext::ENTER_URL));
        actions.push(Hit { rect: field.field, action: Action::Browser(BrowserAction::Address) });
        if let Some(rect) = field.clear { actions.push(Hit { rect, action: Action::Browser(BrowserAction::ClearAddress) }); }
        if browser.draft.is_some() { caret = Some(field.caret); }
        edit_lines.push((LineTarget::Address, field.touch));
        let (key_x, key_y) = key.centre();
        canvas.fill_round_rect(key.x, key.y, key.w, key.h, metrics.dp(9.0), theme.pal.card);
        let ink = if browser.keyboard { theme.pal.accent } else { theme.pal.text };
        canvas.text_center_in(&fonts.heading, lang.pick(crate::texts::ext::KEYBOARD), key_x, key_y, metrics.dp(12.0), ink, key.w);
        actions.push(Hit { rect: key, action: Action::Browser(BrowserAction::Keyboard) });
        for (index, text) in browser.footer_statuses().enumerate() {
            canvas.text_vc(&fonts.heading, text, inset, row.y - metrics.dp(12.0 + index as f32 * 20.0),
                metrics.dp(12.0), theme.pal.accent, Some(row.w - 2.0 * inset));
        }
        if browser.keyboard {
            let enter = if browser.draft.is_some() { lang.pick(crate::texts::ext::GO) } else { lang.pick(crate::texts::ext::ENTER_KEY) };
            keyboard_hits(&mut canvas, theme, fonts, cx.state, enter, &mut actions);
        }
    } else {
        let mut bottom = widgets::paragraph(&mut canvas, theme, fonts, top, &browser.notice);
        if !browser.download_status.is_empty() {
            bottom = widgets::paragraph(&mut canvas, theme, fonts, bottom, &browser.download_status);
        }
        if browser.stopped {
            let rect = widgets::button(&mut canvas, theme, fonts, bottom + metrics.dp(12.0),
                lang.pick(crate::texts::ext::RETRY_BROWSER));
            actions.push(Hit { rect, action: Action::Browser(BrowserAction::Reload) });
            if !browser.address.is_empty() {
                canvas.text_vc(&fonts.heading, &browser.address, metrics.margin, rect.y + rect.h + metrics.dp(24.0),
                    metrics.dp(16.0), theme.pal.placeholder, Some(metrics.w as f32 - 2.0 * metrics.margin));
            }
        }
    }
    Frame { caret, edit_lines, back: false, header: false, ..Frame::new(theme, canvas, actions, "", top) }
}

fn aera_load_manager(cx: &Ctx, browser: &crate::app::AeraBrowser, canvas: &mut Canvas, actions: &mut Vec<Hit>, top: f32) {
    use crate::app::BrowserAction;
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let metrics = theme.m;
    let inset = metrics.dp(12.0);
    let width = metrics.w as f32 - inset * 2.0;
    let button_width = metrics.dp(76.0).min(width * 0.32);
    let line = |canvas: &mut Canvas, text: &str, y, size, ink, available| {
        canvas.text_vc(&fonts.heading, text, inset, y, metrics.dp(size), ink, Some(available));
    };
    let button = |canvas: &mut Canvas, actions: &mut Vec<Hit>, rect: Rect, text, action| {
        let (x, y) = rect.centre();
        canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, metrics.dp(8.0), theme.pal.card);
        canvas.text_center_in(&fonts.heading, text, x, y, metrics.dp(13.0), theme.pal.accent, rect.w);
        actions.push(Hit { rect, action: Action::Browser(action) });
    };
    line(canvas, lang.pick(crate::texts::ext::LOAD_MANAGER), top + metrics.dp(17.0), 21.0, theme.pal.text, width);
    let loading = browser.page_progress.is_some_and(|(loading, _)| loading) && !browser.stopped;
    let page = match browser.page_progress {
        Some((true, percent)) => format!("{} {percent}%", lang.pick(crate::texts::ext::PAGE_LOADING)),
        Some((false, 100)) if browser.notice.is_empty() => lang.pick(crate::texts::ext::PAGE_LOADED).into(),
        _ => lang.pick(crate::texts::ext::PAGE_IDLE).into(),
    };
    let page_y = top + metrics.dp(54.0);
    line(canvas, &page, page_y, 17.0, theme.pal.text, width - if loading { button_width } else { 0.0 });
    if loading {
        let height = metrics.dp(35.0);
        button(canvas, actions, Rect::new(inset + width - button_width, page_y - height / 2.0, button_width, height),
            lang.pick(crate::texts::ext::STOP), BrowserAction::Stop);
    }
    line(canvas, &browser.address, top + metrics.dp(76.0), 13.0, theme.pal.placeholder, width);
    line(canvas, &browser.notice, top + metrics.dp(97.0), 13.0, theme.pal.accent, width);
    let extra = if browser.bilibili_player().is_some() {
        let height = metrics.dp(35.0);
        button(canvas, actions, Rect::new(inset, top + metrics.dp(112.0), width, height),
            lang.pick(crate::texts::ext::OPEN_BILIBILI_EMBED), BrowserAction::BilibiliPlayer);
        metrics.dp(46.0)
    } else { 0.0 };
    line(canvas, lang.pick(crate::texts::ext::FILE_DOWNLOADS), top + metrics.dp(127.0) + extra, 17.0, theme.pal.text, width);
    let entries_y = top + metrics.dp(145.0) + extra;
    let row = metrics.dp(47.0);
    let per_page = (((metrics.h as f32 - entries_y - metrics.dp(56.0)) / row) as usize).max(1);
    let pages = browser.downloads.len().div_ceil(per_page).max(1);
    let page = browser.download_page.min(pages - 1);
    if browser.downloads.is_empty() {
        line(canvas, lang.pick(crate::texts::ext::NO_DOWNLOADS),
            entries_y + row * 0.5, 14.0, theme.pal.placeholder, width);
    }
    for (index, (id, status)) in browser.downloads.iter().skip(page * per_page).take(per_page).enumerate() {
        let y = entries_y + index as f32 * row;
        let label = format!("#{id}  {}", status.label(lang));
        let active = status.active();
        line(canvas, &label, y + row * 0.5, 14.0, theme.pal.text, width - if active { button_width + inset } else { 0.0 });
        if active {
            button(canvas, actions, Rect::new(inset + width - button_width, y + metrics.dp(4.0), button_width, row - metrics.dp(8.0)),
                lang.pick(crate::texts::ext::CANCEL), BrowserAction::CancelDownload(*id));
        }
    }
    if pages > 1 {
        let y = metrics.h as f32 - metrics.dp(47.0);
        let height = metrics.dp(36.0);
        if page > 0 {
            button(canvas, actions, Rect::new(inset, y, button_width, height),
                lang.pick(crate::texts::ext::PREV_PAGE), BrowserAction::DownloadPage(page - 1));
        }
        if page + 1 < pages {
            button(canvas, actions, Rect::new(inset + width - button_width, y, button_width, height),
                lang.pick(crate::texts::ext::NEXT_PAGE), BrowserAction::DownloadPage(page + 1));
        }
        canvas.text_center_in(&fonts.heading, &format!("{}/{pages}", page + 1), inset + width * 0.5, y + height * 0.5,
            metrics.dp(14.0), theme.pal.placeholder, width - button_width * 2.0);
    }
}

fn aera_tone_color(t: &Theme, tone: crate::app::AeraTone) -> Rgba {
    use crate::app::AeraTone;
    match tone {
        AeraTone::Normal => t.pal.text,
        AeraTone::Good => Rgba::rgb(34, 165, 90),
        AeraTone::Warning => Rgba::rgb(218, 138, 16),
        AeraTone::Critical => t.pal.danger,
        AeraTone::Accent => t.pal.accent,
    }
}

fn aera_text_editor(cx: &Ctx, plugin: &crate::app::AeraPage, editor: &crate::app::AeraTextEditor) -> Frame {
    use crate::app::AeraAction;
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let m = &t.m;
    let mut c = page(cx);
    let mut out = Vec::new();
    let mut y = m.content_top;
    if !plugin.title.is_empty() {
        y = widgets::footnote(&mut c, t, f, y, &plugin.title);
    }
    let display_text = if editor.flags.password {
        "•".repeat(editor.line.as_str().chars().count())
    } else {
        editor.line.as_str().to_owned()
    };
    let (field_bottom, caret) = widgets::text_field(&mut c, t, f, y + m.dp(8.0), &display_text);
    let mut next_y = field_bottom + m.dp(10.0);
    if editor.line.is_empty() && !editor.placeholder.is_empty() {
        next_y = widgets::footnote(&mut c, t, f, next_y, &editor.placeholder);
    }
    let gap = m.dp(8.0);
    let total_w = m.w as f32 - m.margin * 2.0;
    let btn_w = (total_w - gap * 2.0) / 3.0;
    let btn_h = m.dp(44.0);
    let actions = [
        (l.pick(texts::common::CANCEL), AeraAction::CancelTextInput, t.pal.card, t.pal.text),
        (l.among("清空", "清除", "Clear"), AeraAction::ClearTextInput, t.pal.card, t.pal.subtitle),
        (l.among("完成", "完成", "Done"), AeraAction::SubmitTextInput, t.pal.accent, Rgba::rgb(255, 255, 255)),
    ];
    for (idx, (label, act, bg, fg)) in actions.into_iter().enumerate() {
        let rect = Rect::new(m.margin + idx as f32 * (btn_w + gap), next_y + m.dp(6.0), btn_w, btn_h);
        c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, bg);
        c.text_center_in(&f.heading, label, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, m.row_title_px, fg, rect.w - m.dp(12.0));
        out.push(Hit { rect, action: Action::Aera(act) });
    }
    let enter = if editor.flags.multiline {
        l.among("换行", "換行", "Newline")
    } else {
        l.among("完成", "完成", "Done")
    };
    keyboard_hits(&mut c, t, f, s, enter, &mut out);
    Frame { caret: Some(caret), ..Frame::new(t, c, out, editor.title.clone(), m.content_top) }
}

fn aera_file_picker(cx: &Ctx, picker: &crate::app::AeraFilePicker) -> Frame {
    let (t, l) = (cx.t, cx.state.lang);
    let m = &t.m;
    let mut measure = Canvas::band(m.w, m.h, 0..0, 0..0, t.pal.bg);
    let (bottom, _) = draw_aera_file_picker(cx, picker, &mut measure);
    let mut canvas = sheet(cx, fitted(t, bottom), t.pal.bg);
    let (_, hits) = draw_aera_file_picker(cx, picker, &mut canvas);
    let title = if picker.folders {
        l.among("选择文件夹", "選擇資料夾", "Select Folder")
    } else {
        l.among("选择文件", "選擇檔案", "Select File")
    };
    Frame::new(t, canvas, hits, title, m.content_top)
}

fn draw_aera_file_picker(cx: &Ctx, picker: &crate::app::AeraFilePicker, canvas: &mut Canvas) -> (f32, Vec<Hit>) {
    use crate::app::AeraAction;
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let m = &t.m;
    let mut y = m.content_top;
    let mut out = Vec::new();
    y = widgets::paragraph(canvas, t, f, y, &picker.directory);
    if !picker.extensions.is_empty() {
        let filter_label = format!(
            "{}: {}",
            l.among("筛选", "篩選", "Filter"),
            picker.extensions.join(", ")
        );
        y = widgets::footnote(canvas, t, f, y, &filter_label);
    }
    let gap = m.dp(8.0);
    let total_w = m.w as f32 - m.margin * 2.0;
    let btn_h = m.dp(42.0);
    let can_up = picker.directory != "/" && !picker.directory.is_empty();
    let count = 1 + usize::from(can_up) + usize::from(picker.folders);
    let btn_w = (total_w - gap * (count.saturating_sub(1) as f32)) / count as f32;
    let mut slot = 0;
    let mut add_btn = |label: &str, act: AeraAction, bg: Rgba, fg: Rgba| {
        let rect = Rect::new(m.margin + slot as f32 * (btn_w + gap), y + m.dp(6.0), btn_w, btn_h);
        canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, bg);
        canvas.text_center_in(&f.heading, label, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, m.sub_px, fg, rect.w - m.dp(10.0));
        out.push(Hit { rect, action: Action::Aera(act) });
        slot += 1;
    };
    if can_up {
        add_btn(l.among("上一级", "上一層", "Up"), AeraAction::PickUp, t.pal.card, t.pal.text);
    }
    if picker.folders {
        add_btn(l.among("使用此文件夹", "使用此資料夾", "Use this folder"), AeraAction::PickUseFolder, t.pal.accent, Rgba::rgb(255, 255, 255));
    }
    add_btn(l.pick(texts::common::CANCEL), AeraAction::PickCancel, t.pal.card, t.pal.danger);
    y += btn_h + m.dp(16.0);
    match &picker.entries {
        Ok(entries) if entries.is_empty() => {
            y = widgets::paragraph(canvas, t, f, y, l.among("此目录没有可选项。", "此目錄沒有可選項。", "No matching items in this folder."));
        }
        Ok(entries) => {
            let rows: Vec<_> = entries.iter().map(|entry| {
                let mut row = Row::new(&entry.name);
                if entry.is_dir {
                    row = row.icon(BLUE, Icon::Folder).trail(Trail::Arrow);
                } else {
                    row = row.trail(Trail::None);
                }
                row
            }).collect();
            let list = widgets::list(canvas, t, f, y, &rows);
            for (index, rect) in list.rows.into_iter().enumerate() {
                out.push(Hit { rect, action: Action::Aera(AeraAction::PickNavigate(index)) });
            }
            y = list.bottom;
        }
        Err(error) => {
            y = widgets::paragraph(canvas, t, f, y, error);
        }
    }
    (y, out)
}

fn aera_operation_prompt(cx: &Ctx, plugin: &crate::app::AeraPage, op: &crate::app::AeraOperationPrompt) -> Frame {
    use crate::app::AeraAction;
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let m = &t.m;
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let mut y = m.content_top;
    if !plugin.title.is_empty() {
        y = widgets::footnote(&mut c, t, f, y, &plugin.title);
    }
    y = widgets::paragraph_card(&mut c, t, f, y + m.dp(8.0), &op.prompt);
    let gap = m.dp(10.0);
    let total_w = m.w as f32 - m.margin * 2.0;
    let half_w = (total_w - gap) / 2.0;
    let btn_h = m.dp(48.0);
    let btn_y = y + m.dp(18.0);
    let cancel_rect = Rect::new(m.margin, btn_y, half_w, btn_h);
    c.fill_round_rect(cancel_rect.x, cancel_rect.y, cancel_rect.w, cancel_rect.h, btn_h / 2.0, t.pal.card);
    c.text_center_in(&f.heading, l.pick(texts::common::CANCEL), cancel_rect.x + cancel_rect.w / 2.0, cancel_rect.y + btn_h / 2.0, m.row_title_px, t.pal.text, cancel_rect.w - m.dp(12.0));
    out.push(Hit { rect: cancel_rect, action: Action::Aera(AeraAction::DenyOperation(op.request_id)) });
    let approve_rect = Rect::new(m.margin + half_w + gap, btn_y, half_w, btn_h);
    let approve_bg = if op.destructive { t.pal.danger } else { t.pal.accent };
    c.fill_round_rect(approve_rect.x, approve_rect.y, approve_rect.w, approve_rect.h, btn_h / 2.0, approve_bg);
    c.text_center_in(&f.heading, l.among("允许", "允許", "Allow"), approve_rect.x + approve_rect.w / 2.0, approve_rect.y + btn_h / 2.0, m.row_title_px, Rgba::rgb(255, 255, 255), approve_rect.w - m.dp(12.0));
    out.push(Hit { rect: approve_rect, action: Action::Aera(AeraAction::ApproveOperation(op.request_id)) });
    Frame::new(t, fit(c, t, btn_y + btn_h), out, op.title.clone(), m.content_top)
}

fn draw_aera_button(
    canvas: &mut Canvas,
    t: &Theme,
    f: &Fonts,
    rect: Rect,
    button: &crate::app::AeraButton,
    readable: bool,
) {
    use crate::app::AeraButtonStyle;
    let m = &t.m;
    let (bg, title_fg, detail_fg) = if button.disabled {
        (t.pal.card, t.pal.placeholder, t.pal.placeholder)
    } else {
        match button.style {
            AeraButtonStyle::Primary => (t.pal.accent, Rgba::rgb(255, 255, 255), Rgba::rgb(255, 255, 255).with_alpha(215)),
            AeraButtonStyle::Destructive => (t.pal.danger, Rgba::rgb(255, 255, 255), Rgba::rgb(255, 255, 255).with_alpha(215)),
            AeraButtonStyle::Normal => (t.pal.card, t.pal.text, t.pal.subtitle),
        }
    };
    let radius = if button.detail.is_empty() && !button.tile { rect.h / 2.0 } else { m.card_radius };
    canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, radius, bg);
    let title_px = if readable { m.row_title_px * 1.1 } else { m.row_title_px };
    let detail_px = if readable { m.sub_px * 1.1 } else { m.sub_px };
    let pad = m.inner;
    let max_w = (rect.w - pad * 2.0).max(16.0);
    if button.detail.is_empty() {
        canvas.text_center_in(&f.heading, &button.title, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, title_px, title_fg, max_w);
    } else {
        canvas.text_vc(&f.heading, &button.title, rect.x + pad, rect.y + rect.h * 0.36, title_px, title_fg, Some(max_w));
        canvas.text_vc(&f.body, &button.detail, rect.x + pad, rect.y + rect.h * 0.68, detail_px, detail_fg, Some(max_w));
    }
}

fn draw_aera(cx: &Ctx, canvas: &mut Canvas) -> (f32, Vec<Hit>) {
    use crate::app::{AeraAction, AeraRow};
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let m = &t.m;
    let mut y = m.content_top;
    let mut out = Vec::new();
    let Some(plugin) = &cx.state.aera else {
        return (y, out);
    };
    if !plugin.body.is_empty() {
        y = widgets::paragraph(canvas, t, f, y, &plugin.body);
    }
    if let Some(activity) = &plugin.activity {
        let done = activity.progress.map(|value| (value as f32 / 10000.0).clamp(0.0, 1.0));
        y = widgets::progress_card(canvas, t, f, y + m.dp(6.0), &activity.title, &activity.detail, done) + m.dp(6.0);
        if activity.active && activity.cancellable && !activity.cancelling {
            let rect = Rect::new(m.margin, y, m.w as f32 - m.margin * 2.0, m.dp(40.0));
            canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, t.pal.danger_soft);
            canvas.text_center_in(&f.heading, l.pick(texts::common::CANCEL), rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, m.sub_px, t.pal.danger, rect.w - m.dp(12.0));
            out.push(Hit { rect, action: Action::Aera(AeraAction::CancelActivity) });
            y = rect.y + rect.h + m.dp(8.0);
        }
    }
    if plugin.background {
        let rect = Rect::new(m.margin, y + m.dp(4.0), m.w as f32 - m.margin * 2.0, m.dp(38.0));
        canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, t.pal.card);
        let label = l.among("后台运行中 · 点击彻底停止", "背景執行中 · 點擊徹底停止", "Running in background · Tap to stop");
        canvas.text_center_in(&f.body, label, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, m.sub_px, t.pal.accent, rect.w - m.dp(16.0));
        out.push(Hit { rect, action: Action::Aera(AeraAction::StopBackground) });
        y = rect.y + rect.h + m.dp(10.0);
    }

    let mut metric_batch: Vec<(String, String, crate::app::AeraTone)> = Vec::new();
    let flush_metrics = |canvas: &mut Canvas, y: &mut f32, batch: &mut Vec<(String, String, crate::app::AeraTone)>| {
        if batch.is_empty() {
            return;
        }
        let rows: Vec<_> = batch.iter().map(|(name, value, tone)| {
            let mut row = Row::new(name).trail(Trail::Text(value));
            if *tone != crate::app::AeraTone::Normal {
                row = row.tint(aera_tone_color(t, *tone));
            }
            row
        }).collect();
        *y = widgets::list(canvas, t, f, *y + m.dp(4.0), &rows).bottom + m.dp(4.0);
        batch.clear();
    };

    for row in &plugin.rows {
        match row {
            AeraRow::Section(title) => {
                flush_metrics(canvas, &mut y, &mut metric_batch);
                y = widgets::section(canvas, t, f, y, title);
            }
            AeraRow::Metric { title, value, tone, .. } => {
                metric_batch.push((title.clone(), value.clone(), *tone));
            }
            AeraRow::Progress { title, detail, progress, tone, .. } => {
                flush_metrics(canvas, &mut y, &mut metric_batch);
                let frac = (*progress as f32 / 10000.0).clamp(0.0, 1.0);
                let card_x = m.margin;
                let card_w = m.w as f32 - m.margin * 2.0;
                let x = card_x + m.inner;
                let width = card_w - m.inner * 2.0;
                let card_top = y + m.dp(6.0);
                let title_y = card_top + m.dp(24.0);
                let bar_y = title_y + m.dp(16.0);
                let detail_y = bar_y + m.dp(22.0);
                let card_h = if detail.is_empty() { m.dp(60.0) } else { m.dp(78.0) };
                canvas.fill_round_rect(card_x, card_top, card_w, card_h, m.card_radius, t.pal.card);
                canvas.text_vc(&f.heading, title, x, title_y, m.row_title_px, t.pal.text, Some(width));
                let bar_h = m.dp(6.0);
                let fill = if *tone == crate::app::AeraTone::Normal { t.pal.accent } else { aera_tone_color(t, *tone) };
                canvas.fill_round_rect(x, bar_y, width, bar_h, bar_h / 2.0, t.pal.track);
                if frac > 0.0 {
                    canvas.fill_round_rect(x, bar_y, (width * frac).max(bar_h), bar_h, bar_h / 2.0, fill);
                }
                if !detail.is_empty() {
                    canvas.text_vc(&f.body, detail, x, detail_y, m.sub_px, t.pal.subtitle, Some(width));
                }
                y = card_top + card_h + m.dp(4.0);
            }
            AeraRow::TextInput { id, title, value, placeholder, flags, .. } => {
                flush_metrics(canvas, &mut y, &mut metric_batch);
                let preview = if value.is_empty() {
                    placeholder.as_str()
                } else if flags.password {
                    "••••••••"
                } else {
                    value.as_str()
                };
                let mut r = Row::new(title)
                    .subtitle(if preview.is_empty() { l.among("点击输入", "點擊輸入", "Tap to edit") } else { preview })
                    .trail(if flags.disabled { Trail::None } else { Trail::Arrow });
                if flags.disabled {
                    r = r.tint(t.pal.placeholder);
                }
                let list = widgets::list(canvas, t, f, y + m.dp(4.0), &[r]);
                if !flags.disabled && let Some(rect) = list.rows.first().copied() {
                    out.push(Hit { rect, action: Action::Aera(AeraAction::OpenTextInput(*id)) });
                }
                y = list.bottom + m.dp(4.0);
            }
        }
    }
    flush_metrics(canvas, &mut y, &mut metric_batch);

    if !plugin.buttons.is_empty() {
        y += m.dp(8.0);
        let total_w = m.w as f32 - m.margin * 2.0;
        let grid = plugin.layout.grid() && total_w >= m.dp(280.0);
        let readable = plugin.layout.readable();
        let gap = m.dp(8.0);
        if grid {
            let col_w = (total_w - gap) / 2.0;
            let row_h = m.dp(if readable { 70.0 } else { 60.0 });
            for (index, button) in plugin.buttons.iter().enumerate() {
                let col = (index % 2) as f32;
                let row_y = y + (index / 2) as f32 * (row_h + gap);
                let rect = Rect::new(m.margin + col * (col_w + gap), row_y, col_w, row_h);
                draw_aera_button(canvas, t, f, rect, button, readable);
                if !button.disabled {
                    out.push(Hit { rect, action: Action::AeraButton(button.id) });
                }
            }
            let rows = plugin.buttons.len().div_ceil(2);
            y += rows as f32 * (row_h + gap);
        } else {
            for button in &plugin.buttons {
                let h = m.dp(if button.detail.is_empty() {
                    if readable { 54.0 } else { 48.0 }
                } else if readable {
                    68.0
                } else {
                    60.0
                });
                let rect = Rect::new(m.margin, y, total_w, h);
                draw_aera_button(canvas, t, f, rect, button, readable);
                if !button.disabled {
                    out.push(Hit { rect, action: Action::AeraButton(button.id) });
                }
                y = rect.y + rect.h + gap;
            }
        }
    }
    if !plugin.status.is_empty() {
        y = widgets::footnote(canvas, t, f, y + m.dp(4.0), &plugin.status);
    }
    (y, out)
}

pub fn clock(cx: &Ctx) -> Frame {
    let (theme, fonts, state) = (cx.t, cx.f, cx.state);
    let (metrics, lang, timers) = (&theme.m, state.lang, &state.clock_tools);
    let tabs = [ClockTab::Clock, ClockTab::Stopwatch, ClockTab::Countdown];
    let labels = [lang.pick(CLOCK_TITLE), lang.pick(crate::texts::ext::STOPWATCH), lang.pick(crate::texts::ext::COUNTDOWN)];
    let mut canvas = page(cx);
    let mut out = Vec::new();
    let mut bar = Canvas::new(metrics.w, metrics.dp(82.0).ceil() as u32);
    bar.clear(theme.pal.bg);
    let gap = metrics.dp(6.0);
    let tab_width = (metrics.w as f32 - 2.0 * metrics.margin - 2.0 * gap) / 3.0;
    let mut tab_hits = Vec::new();
    for (index, (&tab, label)) in tabs.iter().zip(labels).enumerate() {
        let rect = Rect::new(metrics.margin + index as f32 * (tab_width + gap), metrics.dp(8.0), tab_width, metrics.dp(46.0));
        tool_button(&mut bar, theme, fonts, rect, label, tab == timers.tab);
        tab_hits.push(Hit { rect, action: Action::Clock(ClockAction::Select(tab)) });
    }
    let x = metrics.w as f32 / 2.0;
    let top = metrics.content_top;
    let face = clock_face_y(theme);
    match timers.tab {
        ClockTab::Clock => {
            canvas.text_center(&fonts.display, &fmt::clock(state.now, state.zone()), x, face, metrics.dp(62.0), theme.pal.text);
            canvas.text_center_in(&fonts.body, &fmt::date(lang, state.now, state.zone()), x, face + metrics.dp(72.0), metrics.dp(18.0), theme.pal.subtitle, x * 2.0 - metrics.margin * 2.0);
            canvas.text_center_in(&fonts.body, state.zone_name(), x, face + metrics.dp(106.0), metrics.dp(16.0), theme.pal.subtitle, x * 2.0 - metrics.margin * 2.0);
        }
        mode => {
            let seconds = timers.seconds(mode);
            if mode == ClockTab::Countdown && timers.editable() {
                let names = [lang.pick(crate::texts::ext::HOURS), lang.pick(crate::texts::ext::MINUTES), lang.pick(crate::texts::ext::SECONDS)];
                let width = (metrics.w as f32 - 2.0 * metrics.margin - 2.0 * gap) / 3.0;
                for (unit, label) in names.into_iter().enumerate() {
                    let left = metrics.margin + unit as f32 * (width + gap);
                    let middle = left + width / 2.0;
                    canvas.text_center_in(&fonts.body, label, middle, face - metrics.dp(64.0), metrics.sub_px, theme.pal.subtitle, width);
                    canvas.text_center(&fonts.display, &format!("{:02}", timers.preset[unit]), middle, face + metrics.dp(16.0), metrics.dp(39.0), theme.pal.text);
                    for (up, offset, glyph) in [(true, -50.0, "+"), (false, 46.0, "−")] {
                        let rect = Rect::new(left, face + metrics.dp(offset), width, metrics.dp(40.0));
                        tool_button(&mut canvas, theme, fonts, rect, glyph, false);
                        out.push(Hit { rect, action: Action::Clock(ClockAction::Adjust { unit, up }) });
                    }
                }
            } else {
                timer_readout(&mut canvas, theme, fonts, face, timers.milliseconds(mode));
            }
            let action_top = metrics.h as f32 - bar.h as f32 - metrics.dp(62.0);
            let width = (metrics.w as f32 - metrics.margin * 2.0 - gap) / 2.0;
            let running = timers.running(mode);
            let can_toggle = mode == ClockTab::Stopwatch || running || seconds > 0;
            let reset = lang.pick(crate::texts::ext::RESET);
            let toggle = if running { lang.pick(crate::texts::ext::PAUSE) } else { lang.pick(crate::texts::ext::START) };
            for (index, (action, label, enabled)) in [(ClockAction::Reset(mode), reset, true), (ClockAction::Toggle(mode), toggle, can_toggle)].into_iter().enumerate() {
                let rect = Rect::new(metrics.margin + index as f32 * (width + gap), action_top, width, metrics.dp(48.0));
                tool_button(&mut canvas, theme, fonts, rect, label, index != 0 && enabled);
                if enabled { out.push(Hit { rect, action: Action::Clock(action) }); }
            }
        }
    }
    let dock = Some(Dock { canvas: bar, hits: tab_hits });
    Frame { dock, ..Frame::new(theme, canvas, out, lang.pick(CLOCK_TITLE), top) }
}

pub(crate) fn clock_face_y(theme: &Theme) -> f32 {
    let metrics = &theme.m;
    (metrics.content_top + metrics.dp(110.0)).min(metrics.h as f32 - metrics.dp(82.0).ceil() - metrics.dp(240.0))
}

fn timer_readout(canvas: &mut Canvas, theme: &Theme, fonts: &Fonts, center_y: f32, milliseconds: u64) {
    let metrics = &theme.m;
    let face = &fonts.display;
    let seconds = crate::app::duration_text(milliseconds / 1000);
    let fraction = format!(".{:03}", milliseconds % 1000);
    let main_size = metrics.dp(62.0);
    let small_size = metrics.dp(29.0);
    let gap = metrics.dp(5.0);
    let main_width = canvas.text_width(face, &seconds, main_size);
    let fraction_width = canvas.text_width(face, &fraction, small_size);
    let width = main_width + gap + fraction_width;
    let scale = ((metrics.w as f32 - 2.0 * metrics.margin) / width).min(1.0);
    let x = (metrics.w as f32 - width * scale) / 2.0;
    let (ink_top, ink_bottom) = face.ink(main_size * scale);
    let baseline = center_y - (ink_top + ink_bottom) / 2.0;
    canvas.text(face, &seconds, x, baseline, main_size * scale, theme.pal.text, None);
    canvas.text(face, &fraction, x + (main_width + gap) * scale, baseline, small_size * scale, theme.pal.subtitle, None);
}

pub(crate) fn countdown_done_button(theme: &Theme) -> Rect {
    let metrics = &theme.m;
    let width = (metrics.w as f32 - 2.0 * metrics.margin).min(metrics.dp(300.0));
    Rect::new((metrics.w as f32 - width) / 2.0, metrics.h as f32 - metrics.dp(82.0), width, metrics.dp(48.0))
}

pub(crate) fn countdown_done(canvas: &mut Canvas, theme: &Theme, fonts: &Fonts, lang: Lang, duration_ms: u64, pressed: bool) {
    let metrics = &theme.m;
    let button = countdown_done_button(theme);
    let center = metrics.w as f32 / 2.0;
    let width = metrics.w as f32 - 2.0 * metrics.margin;
    let face = (metrics.content_top + button.y) / 2.0;
    canvas.clear(theme.pal.bg);
    canvas.text_center_in(&fonts.heading, lang.pick(crate::texts::ext::COUNTDOWN_DONE), center, face - metrics.dp(93.0), metrics.dp(32.0), theme.pal.text, width);
    canvas.text_center_in(&fonts.body, lang.pick(crate::texts::ext::COUNTDOWN_TOTAL), center, face - metrics.dp(34.0), metrics.dp(17.0), theme.pal.subtitle, width);
    timer_readout(canvas, theme, fonts, face + metrics.dp(17.0), duration_ms);
    let mut button_theme = *theme;
    if pressed {
        button_theme.pal.accent = over(theme.pal.button_press, theme.pal.accent);
    }
    tool_button(canvas, &button_theme, fonts, button, lang.pick(texts::common::DONE), true);
}

fn tool_button(canvas: &mut Canvas, theme: &Theme, fonts: &Fonts, rect: Rect, label: &str, selected: bool) {
    let (fill, ink) = if selected { (theme.pal.accent, Rgba::rgb(255, 255, 255)) } else { (theme.pal.card, theme.pal.text) };
    canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fill);
    canvas.text_center_in(&fonts.heading, label, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, theme.m.row_title_px, ink, rect.w - theme.m.dp(8.0));
}

pub fn calculator(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = page(cx);
    let m = &t.m;
    let top = m.content_top;
    let gap = m.dp(10.0);
    let bottom = m.h as f32 - m.dp(27.0);
    let cell_h = ((bottom - top - m.dp(125.0) - 4.0 * gap) / 5.0).clamp(m.dp(30.0), m.dp(62.0));
    let grid_top = bottom - 5.0 * cell_h - 4.0 * gap;
    let display = Rect::new(m.margin, top, m.w as f32 - 2.0 * m.margin, (grid_top - top - m.dp(18.0)).max(m.dp(76.0)));
    c.fill_round_rect(display.x, display.y, display.w, display.h, m.card_radius, t.pal.card);
    let room = display.w - m.dp(40.0);
    let right = display.x + display.w - m.dp(20.0);
    let expression = s.calculator.expression();
    let mut shown = expression.as_str();
    while !shown.is_empty() && c.text_width(&f.body, shown, m.dp(17.0)) > room - m.dp(18.0) {
        shown = &shown[shown.chars().next().unwrap().len_utf8()..];
    }
    let expression = if shown.len() == expression.len() { expression.clone() } else { format!("…{shown}") };
    let width = c.text_width(&f.body, &expression, m.dp(17.0));
    c.text_vc(&f.body, &expression, right - width, display.y + display.h - m.dp(78.0), m.dp(17.0), t.pal.subtitle, Some(room));
    let result = if s.calculator.display() == "错误" { l.pick(crate::texts::ext::ERROR) } else { s.calculator.display() };
    let size = m.dp(42.0) * (room / c.text_width(&f.display, result, m.dp(42.0)).max(1.0)).min(1.0);
    let width = c.text_width(&f.display, result, size);
    c.text_vc(&f.display, result, right - width, display.y + display.h - m.dp(36.0), size, t.pal.text, Some(room));
    let labels = [
        ["C", "±", "%", "÷"],
        ["7", "8", "9", "×"],
        ["4", "5", "6", "−"],
        ["1", "2", "3", "+"],
        ["DEL", "0", ".", "="],
    ];
    let keys = [
        [CalcKey::Clear, CalcKey::Sign, CalcKey::Percent, CalcKey::Divide],
        [CalcKey::Digit(7), CalcKey::Digit(8), CalcKey::Digit(9), CalcKey::Multiply],
        [CalcKey::Digit(4), CalcKey::Digit(5), CalcKey::Digit(6), CalcKey::Subtract],
        [CalcKey::Digit(1), CalcKey::Digit(2), CalcKey::Digit(3), CalcKey::Add],
        [CalcKey::Backspace, CalcKey::Digit(0), CalcKey::Decimal, CalcKey::Equals],
    ];
    let cell_w = (display.w - gap * 3.0) / 4.0;
    let mut out = Vec::new();
    for row in 0..5 {
        for col in 0..4 {
            let r = Rect::new(display.x + col as f32 * (cell_w + gap), grid_top + row as f32 * (cell_h + gap), cell_w, cell_h);
            let key = keys[row][col];
            let accent = col == 3;
            c.fill_round_rect(r.x, r.y, r.w, r.h, r.h / 2.0, if accent { t.pal.accent } else { t.pal.card });
            c.text_center(&f.heading, labels[row][col], r.x + r.w / 2.0, r.y + r.h / 2.0, m.dp(22.0), if accent { Rgba::rgb(255, 255, 255) } else { t.pal.text });
            out.push(Hit { rect: r, action: Action::Calculator(key) });
        }
    }
    Frame::new(t, c, out, l.pick(CALCULATOR_TITLE), top)
}


/// Preferences, opening with the stock「显示与亮度」theme previews.
pub fn settings(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let themes = widgets::theme_picker(&mut c, t, f, l, top + t.m.dp(8.9));
    out.extend(hits(&themes.rows, &[Action::Theme { dark: false }, Action::Theme { dark: true }]));
    let mut y = widgets::section(&mut c, t, f, themes.bottom, l.pick(texts::settings::BRIGHTNESS));
    let off = fmt::screen_off(l, SCREEN_OFF[s.screen_off]);
    let below = Row::new(l.pick(texts::page::SCREEN_TIMEOUT))
        .subtitle(l.pick(if SCREEN_OFF[s.screen_off].is_none() { texts::screen_off::STAYS_ON } else { texts::screen_off::NOTE }))
        .trail(Trail::Value(&off));
    let slider = widgets::slider_card(&mut c, t, f, y, Caption::Sun, l.pick(texts::settings::SCREEN_BRIGHTNESS), s.brightness, Some(below));
    out.push(Hit { rect: slider.track, action: Action::Slider(Slider::Brightness) });
    if let Some(r) = slider.below {
        out.push(Hit { rect: r, action: Action::OpenChoice(ChoiceMenu::ScreenOff) });
    }
    y = widgets::section(&mut c, t, f, slider.bottom, l.pick(texts::settings::VIBRATION));
    let below = Row::new(l.pick(texts::settings::TOUCH_VIBRATION)).trail(Trail::Switch(s.vibrate));
    let vibration = widgets::slider_card(&mut c, t, f, y, Caption::Vibrate, l.pick(texts::settings::VIBRATION_INTENSITY), s.vibration, Some(below));
    out.push(Hit { rect: vibration.track, action: Action::Slider(Slider::Vibration) });
    if let Some(r) = vibration.below {
        out.push(Hit { rect: r, action: Action::Toggle(Switch::Vibrate) });
    }
    let after_sound = if s.raphael_layout.is_some() {
        let volume = widgets::slider_card(&mut c, t, f, vibration.bottom + t.m.card_gap, Caption::Volume,
            l.pick(crate::texts::ext::MEDIA_VOLUME), s.media_volume, None);
        out.push(Hit { rect: volume.track, action: Action::Slider(Slider::MediaVolume) });
        volume.bottom
    } else { vibration.bottom };
    y = widgets::section(&mut c, t, f, after_sound, l.pick(texts::settings::GENERAL));
    let general = widgets::list(&mut c, t, f, y, &[
        Row::new(wallpaper_title(l)).icon(PURPLE, Icon::Wallpaper).trail(Trail::Value(if s.wallpaper.is_some() {
            l.pick(crate::texts::ext::APPLIED)
        } else { l.pick(crate::texts::ext::DEFAULT_VAL) })),
        Row::new(l.pick(texts::page::LANGUAGE)).icon(BLUE, Icon::Globe).trail(Trail::Value(l.name())),
        Row::new(l.pick(texts::page::TIME_ZONE)).icon(ORANGE, Icon::Clock).trail(Trail::Value(s.zone_name())),
    ]);
    out.extend(hits(&general.rows, &[Action::Open(Screen::Wallpaper), Action::OpenChoice(ChoiceMenu::Language), Action::Open(Screen::TimeZone)]));
    y = widgets::section(&mut c, t, f, general.bottom, l.pick(texts::settings::FILE_TRANSFER));
    let can_transfer = s.data.storage_open();
    let mut transfer = Row::new(l.pick(crate::texts::ext::USB_MTP_TRANSFER))
        .icon(if can_transfer { BLUE } else { SLATE }, Icon::Usb)
        .trail(Trail::Switch(s.file_transfer_on()));
    if !can_transfer {
        transfer = transfer.tint(t.pal.subtitle);
    }
    let has_wifi_transfer = s.offers(Screen::WifiTransfer);
    let mut transfer_rows = vec![transfer];
    if has_wifi_transfer {
        let wifi_status = if s.wifi_transfer_on() {
            l.pick(crate::texts::ext::ENABLED)
        } else {
            l.pick(crate::texts::ext::DISABLED)
        };
        transfer_rows.push(
            Row::new(l.pick(crate::texts::ext::WIFI_TRANSFER))
                .icon(if s.wifi_transfer_on() { GREEN } else { BLUE }, Icon::Wlan)
                .trail(Trail::Value(wifi_status)),
        );
    }
    let usb = widgets::list(&mut c, t, f, y, &transfer_rows);
    if can_transfer {
        out.extend(hits(&usb.rows[..1], &[Action::Toggle(Switch::FileTransfer)]));
    }
    if has_wifi_transfer {
        out.extend(hits(&usb.rows[1..2], &[Action::Open(Screen::WifiTransfer)]));
    }
    y = widgets::footnote(&mut c, t, f, usb.bottom, l.pick(texts::settings::FILE_TRANSFER_NOTE));
    y = widgets::section(&mut c, t, f, y, l.pick(crate::texts::ext::SETTINGS_SECURITY));
    let security = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(crate::texts::ext::SETTINGS_INSTALL)).icon(GREEN, Icon::Install),
        Row::new(aera_title(l)).icon(BLUE, Icon::Shield),
    ]);
    out.extend(hits(&security.rows, &[Action::Open(Screen::InstallSettings), Action::Open(Screen::AeraSettings)]));
    y = widgets::section(&mut c, t, f, security.bottom, l.pick(texts::settings::DEBUGGING));
    let debug = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::page::TERMINAL)).icon(SLATE, Icon::Terminal),
    ]);
    out.extend(hits(&debug.rows, &[Action::Open(Screen::Terminal)]));
    y = widgets::section(&mut c, t, f, debug.bottom, l.pick(texts::settings::ABOUT));
    let mut rows = vec![Row::new(l.pick(texts::page::ABOUT)).trail(Trail::Value(VERSION))];
    let mut opens = vec![Action::Open(Screen::About)];
    if s.offers(Screen::SkywardUpdate) {
        let row = Row::new(l.pick(texts::page::SKYWARD_UPDATE));
        rows.push(match skyward_value(cx) {
            Some(value) => row.trail(Trail::Value(value)),
            None => row,
        });
        opens.push(Action::Open(Screen::SkywardUpdate));
    }
    let about = widgets::list(&mut c, t, f, y, &rows);
    out.extend(hits(&about.rows, &opens));
    Frame::new(t, fit(c, t, about.bottom), out, l.pick(texts::page::SETTINGS), top)
}

fn aera_settings(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let top = t.m.content_top;
    let mut c = long_page(cx);
    let mut unofficial = Row::new(l.pick(crate::texts::ext::ALLOW_UNOFFICIAL_AERA))
        .trail(Trail::Switch(s.allow_aera_plugins && s.allow_unofficial_aera_plugins));
    if !s.allow_aera_plugins { unofficial = unofficial.tint(t.pal.subtitle); }
    let list = widgets::list(&mut c, t, f, top, &[
        Row::new(l.pick(crate::texts::ext::ALLOW_AERA))
            .trail(Trail::Switch(s.allow_aera_plugins)),
        unofficial,
    ]);
    let mut out = hits(&list.rows[..1], &[Action::Toggle(Switch::AeraPlugins)]);
    if s.allow_aera_plugins {
        out.extend(hits(&list.rows[1..], &[Action::Toggle(Switch::UnofficialAeraPlugins)]));
    }
    let bottom = widgets::footnote(&mut c, t, f, list.bottom, aera_risk(l));
    let bottom = widgets::paragraph(&mut c, t, f, bottom, l.pick(crate::texts::ext::AERA_UNOFFICIAL_NOTE));
    Frame::new(t, fit(c, t, bottom), out, aera_title(l), top)
}

fn install_settings(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let top = t.m.content_top;
    let mut c = long_page(cx);
    let list = widgets::list(&mut c, t, f, top, &[
        Row::new(l.pick(texts::install::VERIFY_SIGNATURES)).trail(Trail::Switch(s.check_signature)),
        Row::new(l.pick(crate::texts::ext::VERIFY_TRANSFER_FLASH)).trail(Trail::Switch(s.verify_install)),
        Row::new(l.pick(crate::texts::ext::ALLOW_LOW_BATTERY_INSTALL))
            .subtitle(l.pick(crate::texts::ext::LOW_BATTERY_INSTALL_NOTE))
            .trail(Trail::Switch(s.allow_low_battery)),
    ]);
    let out = hits(&list.rows, &[
        Action::Toggle(Switch::Signature),
        Action::Toggle(Switch::VerifyInstall),
        Action::Toggle(Switch::AllowLowBattery),
    ]);
    let bottom = widgets::footnote(&mut c, t, f, list.bottom, l.pick(crate::texts::ext::VERIFY_TRANSFER_NOTE));
    Frame::new(t, fit(c, t, bottom), out, l.pick(crate::texts::ext::SETTINGS_INSTALL), top)
}

fn wallpaper_title(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::THEME_WALLPAPER)
}

pub fn wallpaper(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mut out = Vec::new();
    let mut y = top;
    use crate::app::PictureTarget;
    use crate::texts::ext;
    for (target, title, current, default) in [
        (PictureTarget::Wallpaper, ext::PICTURE_WALLPAPER, s.wallpaper.as_ref().map(|(name, _)| name.as_str()), ext::DEFAULT_BG),
        (PictureTarget::Splash, ext::STARTUP_SPLASH, s.splash.as_deref(), ext::DEFAULT_SPLASH),
    ] {
        y = widgets::section(&mut c, t, f, y, l.pick(title));
        let mut reset = Row::new(l.pick(ext::PICTURE_RESET)).icon(BLUE, Icon::Restore);
        if current.is_none() {
            reset = reset.tint(t.pal.subtitle).trail(Trail::None);
        }
        let card = widgets::list(&mut c, t, f, y, &[
            Row::new(l.pick(ext::PICTURE_CURRENT)).subtitle(current.unwrap_or(l.pick(default))).trail(Trail::None),
            Row::new(l.pick(ext::PICTURE_CHOOSE)).icon(BLUE, Icon::Folder),
            reset,
        ]);
        out.push(Hit { rect: card.rows[1], action: Action::SelectPicture(target) });
        if current.is_some() {
            out.push(Hit { rect: card.rows[2], action: Action::ResetPicture(target) });
        }
        y = card.bottom;
    }
    Frame::new(t, fit(c, t, y), out, wallpaper_title(l), top)
}

pub fn wifi_transfer(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let ip = s.wlan_ip();
    let storage_open = s.data.storage_open();
    let ready = storage_open && ip.is_some();
    let active = s.wifi_transfer_on();
    let mut toggle = Row::new(l.pick(crate::texts::ext::WIFI_TRANSFER_SWITCH))
        .icon(if active { GREEN } else if ready { BLUE } else { SLATE }, Icon::Wlan)
        .trail(Trail::Switch(active));
    if !ready {
        toggle = toggle.tint(t.pal.subtitle);
    }
    let controls = widgets::list(&mut c, t, f, top, &[toggle]);
    if ready {
        out.extend(hits(&controls.rows, &[Action::Toggle(Switch::WifiTransfer)]));
    }
    let status_text = if active {
        l.pick(texts::fastboot::RUNNING)
    } else {
        l.pick(crate::texts::ext::DISABLED)
    };
    let ip_text = ip.map_or_else(|| l.pick(crate::texts::ext::WIFI_NOT_CONNECTED).to_string(), |addr| addr.to_string());
    let url_text = match (ip, active) {
        (Some(addr), true) => format!("http://{addr}:{}", s.wifi_transfer_port),
        (Some(addr), false) => format!("http://{addr}:{} ({})", s.wifi_transfer_port, l.pick(crate::texts::ext::DISABLED)),
        (None, _) => l.pick(crate::texts::ext::UNAVAILABLE).to_string(),
    };
    let mut y = widgets::section(&mut c, t, f, controls.bottom, l.pick(crate::texts::ext::WIFI_TRANSFER_INFO));
    y = widgets::info_card(&mut c, t, f, y, &[
        (l.pick(texts::wlan::STATUS), status_text.to_string()),
        (l.pick(texts::wlan::IP_ADDRESS), ip_text),
        (l.pick(crate::texts::ext::WIFI_TRANSFER_URL), url_text),
        (l.pick(crate::texts::ext::WIFI_TRANSFER_ROOT), "/sdcard".to_string()),
    ]);
    if !storage_open {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::WIFI_TRANSFER_UNLOCK_HINT));
        let unlock = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::page::DECRYPT))]);
        out.extend(hits(&unlock.rows, &[Action::Open(Screen::Decrypt)]));
        y = unlock.bottom;
    } else if ip.is_none() {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::WIFI_TRANSFER_WLAN_HINT));
        let wlan = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::page::WLAN)).icon(BLUE, Icon::Wlan)]);
        out.extend(hits(&wlan.rows, &[Action::Open(Screen::Wlan)]));
        y = wlan.bottom;
    } else if active {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::WIFI_TRANSFER_RUNNING_NOTE));
    } else {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::WIFI_TRANSFER_READY_NOTE));
    }
    Frame::new(t, fit(c, t, y), out, l.pick(crate::texts::ext::WIFI_TRANSFER), top)
}

/// What the settings page says beside its Skyward update entry: an update
/// under way, or a newer release found.
fn skyward_value(cx: &Ctx) -> Option<&'static str> {
    let (s, l) = (cx.state, cx.state.lang);
    if s.updating_skyward() {
        return Some(l.pick(texts::skyward_update::UPDATING));
    }
    match (s.skyward_newest(), &s.skyward_job) {
        (_, Some(SkywardJob { outcome: Some(SkywardEnd::Updated), .. })) => Some(l.pick(texts::skyward_update::UPDATED)),
        (Some(n), _) if n.newer && n.build.is_some() => Some(l.pick(texts::update::NEW_VERSION)),
        _ => None,
    }
}

/// Mount manager: the slot's partitions, each with a switch to mount it
/// read-only or unmount it; one that programs are using says which, and
/// stays.
pub fn mount(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;

    let bottom = match &s.mounts {
        Err(why) => {
            let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::mount::PARTITIONS));
            let y = widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::mount::UNREADABLE)).trail(Trail::None)]).bottom;
            widgets::footnote(&mut c, t, f, y, why)
        }
        Ok(mounts) if mounts.is_empty() => {
            let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::mount::PARTITIONS));
            widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::mount::NONE)).trail(Trail::None)]).bottom
        }
        Ok(mounts) => {
            let (data, partitions): (Vec<_>, Vec<_>) = mounts.iter().enumerate().partition(|(_, row)| row.base == "data");
            let partition_label = l.pick(texts::mount::PARTITIONS);
            let mut y = top;
            if !data.is_empty() {
                y = mount_card(cx, &mut c, y, &data, &mut out);
            }
            if !partitions.is_empty() {
                y = if data.is_empty() {
                    widgets::section_first(&mut c, t, f, top, partition_label)
                } else {
                    widgets::section(&mut c, t, f, y, partition_label)
                };
                y = mount_card(cx, &mut c, y, &partitions, &mut out);
            }
            let y = match &s.mount_failure {
                Some(failure) => widgets::footnote(&mut c, t, f, y, &fmt::mount_failure(l, failure)),
                None => y,
            };
            let about = mount_description(s);
            widgets::footnote(&mut c, t, f, y, &about)
        }
    };

    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::page::MOUNT), top)
}

fn mount_card(cx: &Ctx, canvas: &mut Canvas, top: f32, mounts: &[(usize, &crate::app::MountRow)], hits: &mut Vec<Hit>) -> f32 {
    let lang = cx.state.lang;
    let subtitles: Vec<_> = mounts.iter().map(|(_, row)| {
        if row.base == DATA_PARTITION || row.holders.is_empty() {
            row.point.clone()
        } else {
            texts::mount::in_use_by(lang, &row.point, row.holders.join(lang.pick(texts::list::SEPARATOR)))
        }
    }).collect();
    let rows: Vec<_> = mounts.iter().zip(&subtitles).map(|((_, row), subtitle)| {
        let (title, trail) = if row.base == "data" {
            ("Data", Trail::Value(fmt::data(lang, &cx.state.data)))
        } else if row.holders.is_empty() {
            (row.base.as_str(), Trail::Switch(row.mounted))
        } else {
            (row.base.as_str(), Trail::Text(lang.pick(texts::mount::IN_USE)))
        };
        Row::new(title).subtitle(subtitle).trail(trail)
    }).collect();
    let card = widgets::list(canvas, cx.t, cx.f, top, &rows);
    hits.extend(card.rows.iter().zip(mounts).map(|(&rect, &(index, row))| {
        let action = if row.base == DATA_PARTITION || row.holders.is_empty() {
            Action::MountToggle(index)
        } else {
            Action::Unavailable(lang.pick(texts::mount::CANT_UNMOUNT_IN_USE))
        };
        Hit { rect, action }
    }));
    card.bottom
}

fn mount_description(state: &State) -> String {
    let lang = state.lang;
    if state.raphael_retrofit {
        return lang.pick(crate::texts::ext::MOUNT_LOGICAL_NOTE).into();
    }
    if state.raphael_layout == Some(false) {
        return lang.pick(crate::texts::ext::MOUNT_STATIC_NOTE).into();
    }
    lang.pick(texts::mount::SHOWS).into()
}

/// Who made the recovery, as the About page names them under its version.
const AUTHOR: &str = "© 2026 Kirk Lin";
const RAPHAEL_CONTRIBUTOR: &str = "By chen2940 coolApk@a呀2940";

/// About this device, modelled on the stock「我的设备」: the wordmark, the
/// version and its author over a moving colour field, and the summary,
/// hardware and link cards scrolling over it. Only the cards are drawn
/// here; the canvas is clear wherever the field shows.
pub fn about(cx: &Ctx) -> Frame {
    let (t, f) = (cx.t, cx.f);
    let m = &t.m;
    // The page is drawn whole, under the field: laid out first to learn
    // how tall it comes to, then drawn that tall.
    let (_, _, bottom) = about_cards(cx, &mut Canvas::band(m.w, m.h * 3, 0..0, 0..0, Rgba { r: 0, g: 0, b: 0, a: 0 }));
    let mut c = Canvas::new(m.w, fitted(t, bottom));
    let (out, summary_top, bottom) = about_cards(cx, &mut c);
    let canvas = fit(c, t, bottom);
    let art = HeroArt {
        wordmark: widgets::wordmark(t, f, "Skyward", m.dp(233.7), m.dp(37.8)),
        version: widgets::version_line(t, f, VERSION),
        author: widgets::author_line(t, f, AUTHOR),
        contributor: (cx.info.codename == "raphael").then(|| widgets::contributor_line(t, f, RAPHAEL_CONTRIBUTOR)),
        runs: canvas.runs(),
    };
    Frame { header: false, hero: Some(art), ..Frame::new(t, canvas, out, cx.state.lang.pick(texts::page::ABOUT), summary_top) }
}

/// The phone's processor by its marketing name in `l`, from the phone's
/// settings, or else by its cores.
fn soc(l: Lang, i: &DeviceInfo) -> Option<&str> {
    i.soc.as_ref().map(|n| l.among(n.hans.as_str(), n.hant.as_str(), n.en.as_str()))
}

fn model_label(l: Lang, info: &DeviceInfo) -> &str {
    if info.codename == "raphael" && info.model == skyward_info::RAPHAEL_PREMIUM_MODEL {
        l.among("Redmi K20 Pro 尊享版", "Redmi K20 Pro 尊享版", skyward_info::RAPHAEL_PREMIUM_MODEL)
    } else {
        &info.model
    }
}

pub fn about_text(info: &DeviceInfo, state: &State) -> String {
    use std::fmt::Write;
    let lang = state.lang;
    let unavailable = lang.pick(texts::ext::UNREADABLE);
    let mut output = format!("Skyward {VERSION}\n{AUTHOR}\n");
    if info.codename == "raphael" {
        let _ = writeln!(output, "{RAPHAEL_CONTRIBUTOR}");
    }
    let processor = fmt::cpu(lang, &info.cpu);
    let mut rows = vec![
        (lang.pick(texts::specs::MODEL), model_label(lang, info).into()),
        (lang.pick(texts::specs::CODENAME), info.codename.clone()),
        (lang.pick(texts::specs::PROCESSOR), soc(lang, info).map_or_else(|| processor.clone(), |soc| format!("{soc}, {processor}"))),
        (lang.pick(texts::specs::RAM), fmt::ram(info.ram_kib)),
        (lang.pick(texts::specs::RESOLUTION), info.panel.map(fmt::panel).unwrap_or_else(|| unavailable.into())),
        (lang.pick(texts::specs::SCREEN_SIZE), info.screen.map(fmt::inches).unwrap_or_else(|| unavailable.into())),
        (lang.pick(texts::specs::OS_VERSION), info.os_display_version.as_deref().unwrap_or(unavailable).into()),
        (lang.pick(texts::specs::SYSTEM_KERNEL_VERSION), system_kernel_label(lang, &state.system_kernel).into()),
        (lang.pick(texts::specs::ANDROID_VERSION), info.android.as_ref()
            .map_or_else(|| unavailable.into(), |release| fmt::android(lang, release, info.security_patch.as_ref()))),
        (lang.pick(texts::specs::RECOVERY_KERNEL_VERSION), info.kernel.clone()),
        ("Bootloader", info.boot.unlocked.map_or(unavailable, |unlocked|
            lang.pick(if unlocked { texts::specs::UNLOCKED } else { texts::specs::LOCKED })).into()),
        (lang.pick(texts::specs::VERIFIED_BOOT), info.boot.verified.as_deref()
            .map_or_else(|| unavailable.into(), |verified| fmt::verified(lang, verified))),
        (lang.pick(texts::specs::DATA_PARTITION), fmt::data(lang, &state.data).into()),
        (lang.pick(texts::specs::INTERNAL_STORAGE), internal_storage(lang, info)),
    ];
    if let Some(retrofit) = state.raphael_layout {
        let layout = if retrofit { texts::ext::DYNAMIC_LAYOUT } else { texts::ext::STATIC_LAYOUT };
        rows.push((lang.pick(texts::ext::PARTITION_LAYOUT), lang.pick(layout).into()));
    }
    if let Some(capacity) = info.battery.as_ref().and_then(|battery| fmt::battery_capacity(lang, battery)) {
        rows.push(capacity);
    }
    rows.extend(battery_readings(lang, info));
    rows.extend([(lang.pick(texts::page::LICENSE), "AGPL-3.0".into()), (lang.pick(texts::page::FONTS), "MiSans".into())]);
    for (label, value) in rows {
        let _ = writeln!(output, "{label} = {value}");
    }
    output
}

fn system_kernel_label(lang: Lang, kernel: &SystemKernel) -> &str {
    match kernel {
        SystemKernel::Release(release) => release,
        SystemKernel::Unavailable => lang.pick(texts::ext::UNREADABLE),
        SystemKernel::Reading => lang.pick(texts::installing::GETTING_READY),
    }
}

fn internal_storage(lang: Lang, info: &DeviceInfo) -> String {
    let total = fmt::capacity(info.storage.total);
    match info.storage.free.map(fmt::gb) {
        Some(free) => texts::specs::free_of(lang, free, total),
        None => texts::specs::total_unmounted(lang, total),
    }
}

fn battery_readings(lang: Lang, info: &DeviceInfo) -> Vec<(&'static str, String)> {
    let Some(battery) = &info.battery else {
        return vec![(lang.pick(texts::specs::LEVEL), lang.pick(texts::ext::UNREADABLE).into())];
    };
    let mut rows = vec![(lang.pick(texts::specs::LEVEL), fmt::level(lang, battery))];
    if let Some(value) = battery.temp {
        rows.push((lang.pick(texts::specs::TEMPERATURE), fmt::celsius(value)));
    }
    if let Some(value) = fmt::wear(lang, battery) {
        rows.push((lang.pick(texts::specs::HEALTH), value));
    }
    if let Some(value) = battery.cycles {
        rows.push((lang.pick(texts::specs::CHARGE_CYCLES), texts::specs::cycles(lang, value)));
    }
    if let Some(value) = battery.voltage {
        rows.push((lang.pick(texts::specs::VOLTAGE), fmt::volts(value)));
    }
    rows
}

/// The About page's cards on `c`: what touching them does, where the
/// first starts, and where the last ends.
fn about_cards(cx: &Ctx, c: &mut Canvas) -> (Vec<Hit>, f32, f32) {
    let (t, f, i, l) = (cx.t, cx.f, cx.info, cx.state.lang);
    let m = &t.m;
    let tone = Tone::hero(t);
    let mut out = Vec::new();

    let storage = fmt::storage_used(&i.storage).unwrap_or_else(|| fmt::capacity(i.storage.total));
    let mut facts = vec![
        Fact { title: l.pick(texts::specs::MODEL), value: model_label(l, i).into(), link: false },
        Fact { title: l.pick(texts::specs::STORAGE), value: storage, link: true },
    ];
    if let Some(v) = &i.os_display_version {
        facts.push(Fact { title: l.pick(texts::specs::OS_VERSION), value: v.clone(), link: false });
    }
    if let Some(r) = &i.android {
        facts.push(Fact { title: l.pick(texts::specs::ANDROID_VERSION), value: r.clone(), link: false });
    }
    if let Some(retrofit) = cx.state.raphael_layout {
        facts.push(Fact {
            title: l.pick(crate::texts::ext::PARTITION_LAYOUT),
            value: if retrofit { l.pick(crate::texts::ext::DYNAMIC_LAYOUT) } else { l.pick(crate::texts::ext::STATIC_LAYOUT) }.into(),
            link: true,
        });
    }
    let summary = widgets::facts(c, t, f, m.dp(490.7), &facts, &tone);
    out.push(Hit { rect: summary.rows[1], action: Action::Open(Screen::Specs) });
    if cx.state.raphael_layout.is_some() {
        out.push(Hit { rect: summary.rows[facts.len() - 1], action: Action::Open(Screen::PartitionLayout) });
    }

    let processor = soc(l, i).map_or_else(|| fmt::cpu(l, &i.cpu), str::to_string);
    let mut specs = vec![(l.pick(texts::specs::PROCESSOR), processor), (l.pick(texts::specs::RAM), fmt::ram(i.ram_kib))];
    if let Some(capacity) = i.battery.as_ref().and_then(|b| fmt::battery_capacity(l, b)) {
        specs.push(capacity);
    }
    if let Some(d) = i.screen {
        specs.push((l.pick(texts::specs::SCREEN_SIZE), fmt::inches(d)));
    }
    if let Some(p) = i.panel {
        specs.push((l.pick(texts::specs::RESOLUTION), fmt::panel(p)));
    }
    let y = widgets::spec_card(c, t, f, summary.bottom + m.card_gap, &fmt::model_lines(model_label(l, i)), &specs, &tone);
    let links = widgets::list_toned(c, t, f, y + m.card_gap, &[Row::new(l.pick(texts::page::SPECS)), Row::new(l.pick(texts::page::LOGS))], &tone);
    out.extend(hits(&links.rows, &[Action::Open(Screen::Specs), Action::Open(Screen::Logs)]));
    (out, summary.rows[0].y, links.bottom)
}

/// Every reading the recovery has, modelled on the stock「全部参数与信息」.
pub fn specs(cx: &Ctx) -> Frame {
    let (t, f, i, l) = (cx.t, cx.f, cx.info, cx.state.lang);
    let gap = t.m.card_gap;
    let mut c = long_page(cx);
    let mut out = Vec::new();
    // This page leaves more room under the title than the settings pages.
    let top = t.m.dp(188.0);

    let mut grid = vec![Spec { icon: Outline::Phone, label: l.pick(texts::specs::MODEL), value: fmt::model_lines(model_label(l, i)) }];
    if let Some((label, value)) = i.battery.as_ref().and_then(|b| fmt::battery_capacity(l, b)) {
        grid.push(Spec { icon: Outline::Battery, label, value });
    }
    let cpu = match soc(l, i) {
        Some(soc) => format!("{soc}\n{}", fmt::cpu(l, &i.cpu)),
        None => fmt::cpu(l, &i.cpu),
    };
    grid.push(Spec { icon: Outline::Chip, label: l.pick(texts::specs::PROCESSOR), value: cpu });
    grid.push(Spec { icon: Outline::Memory, label: l.pick(texts::specs::RAM), value: fmt::ram(i.ram_kib) });
    if let Some(p) = i.panel {
        grid.push(Spec { icon: Outline::Resolution, label: l.pick(texts::specs::RESOLUTION), value: fmt::panel(p) });
    }
    if let Some(d) = i.screen {
        grid.push(Spec { icon: Outline::Screen, label: l.pick(texts::specs::SCREEN_SIZE), value: fmt::inches(d) });
    }
    grid.push(Spec { icon: Outline::Storage, label: l.pick(texts::specs::STORAGE_CAPACITY), value: fmt::capacity(i.storage.total) });
    grid.push(Spec { icon: Outline::Tag, label: l.pick(texts::specs::CODENAME), value: i.codename.clone() });
    let mut y = widgets::spec_grid(&mut c, t, f, top, &grid);

    let unavailable = l.pick(texts::ext::UNREADABLE);
    let system_kernel = system_kernel_label(l, &cx.state.system_kernel);
    y = widgets::info_card(&mut c, t, f, y + gap, &[
        (l.pick(texts::specs::OS_VERSION), i.os_display_version.clone().unwrap_or_else(|| unavailable.into())),
        (l.pick(texts::specs::SYSTEM_KERNEL_VERSION), system_kernel.into()),
    ]);
    if let Some(r) = &i.android {
        y = widgets::info_card(&mut c, t, f, y + gap, &[(l.pick(texts::specs::ANDROID_VERSION), fmt::android(l, r, i.security_patch.as_ref()))]);
    }
    y = widgets::info_card(&mut c, t, f, y + gap, &[
        (l.pick(texts::specs::RECOVERY_VERSION), format!("Skyward {VERSION}")),
        (l.pick(texts::specs::RECOVERY_KERNEL_VERSION), i.kernel.clone()),
    ]);

    let mut boot = Vec::new();
    if let Some(unlocked) = i.boot.unlocked {
        let state = if unlocked { texts::specs::UNLOCKED } else { texts::specs::LOCKED };
        boot.push(("Bootloader", l.pick(state).to_string()));
    }
    if let Some(v) = &i.boot.verified {
        boot.push((l.pick(texts::specs::VERIFIED_BOOT), fmt::verified(l, v)));
    }
    boot.push((l.pick(texts::specs::DATA_PARTITION), fmt::data(l, &cx.state.data).to_string()));
    y = widgets::info_card(&mut c, t, f, y + gap, &boot);

    y = widgets::info_card(&mut c, t, f, y + gap, &battery_readings(l, i));
    y = widgets::info_card(&mut c, t, f, y + gap, &[(l.pick(texts::specs::INTERNAL_STORAGE), internal_storage(l, i))]);
    let links = widgets::list(&mut c, t, f, y + gap, &[
        Row::new(l.pick(texts::page::LICENSE)).trail(Trail::Value("AGPL-3.0")),
        Row::new(l.pick(texts::page::FONTS)).trail(Trail::Value("MiSans")),
    ]);
    out.extend(hits(&links.rows, &[Action::Open(Screen::License), Action::Open(Screen::FontLicense)]));
    Frame::new(t, fit(c, t, links.bottom), out, l.pick(texts::page::SPECS), top)
}

/// The data partition and its users' own files. The page opens the
/// partition as it shows, which is how it learns each user's screen lock;
/// a user whose files wait on one is asked with the control that lock is
/// answered with, from the start.
pub fn decrypt(cx: &Ctx) -> Frame {
    let (c, l) = (long_page(cx), cx.state.lang);
    match &cx.state.data {
        Data::Locked { user, keys, checking } => code(cx, c, *user, *keys, *checking),
        Data::Closed => data_status(cx, c, Icon::Lock,
            l.pick(crate::texts::ext::DATA_NOT_MOUNTED), None, None),
        Data::Opening => data_status(
            cx,
            c,
            Icon::Lock,
            l.pick(texts::decrypt::DATA_PARTITION),
            Some(l.pick(texts::decrypt::READING_LOCK)),
            None,
        ),
        Data::Open => data_status(cx, c, Icon::Folder, l.pick(texts::decrypt::DECRYPTED), Some(l.pick(texts::decrypt::SEE_FILES)), None),
        Data::Mounted => data_status(
            cx, c, Icon::Folder,
            l.pick(crate::texts::ext::DATA_MOUNTED),
            Some(l.pick(crate::texts::ext::BOOT_ANDROID_INIT_STORAGE)),
            None,
        ),
        Data::Failed(why) => data_status(cx, c, Icon::Lock, l.pick(texts::decrypt::FAILED), None, Some(why)),
        Data::Erased => data_status(cx, c, Icon::Wipe, l.pick(texts::data::ERASED), Some(l.pick(texts::decrypt::MADE_ANEW)), None),
    }
}

/// How far apart, in dp, the lines of the Decrypt page's title are where
/// it takes more than one.
const TITLE_PITCH: f32 = 32.0;

/// Where the partition stands, under its sign: a line on it, or why it
/// did not open and a way to try again; then the way off the page.
fn data_status(cx: &Ctx, mut c: Canvas, icon: Icon, title: &str, note: Option<&str>, why: Option<&str>) -> Frame {
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let m = &t.m;
    let x = m.w as f32 / 2.0;
    let sign_cy = m.dp(120.0);
    c.fill_circle(x, sign_cy, m.dp(30.0), t.pal.card);
    icons::glyph(&mut c, icon, x, sign_cy, m.dp(40.0), t.pal.accent);
    // What stands under the title moves down by the lines the title takes.
    let room = m.w as f32 - m.title_x * 2.0;
    let title_cy = sign_cy + m.dp(54.0);
    let more = widgets::centred(&mut c, &f.heading, title, x, title_cy, m.dp(24.0), m.dp(TITLE_PITCH), t.pal.text, room);
    let mut out = Vec::new();
    let mut bottom = decrypt_options(cx, &mut c, &mut out, title_cy + more + m.dp(24.0));
    if let Some(note) = note {
        bottom += m.dp(23.0);
        bottom += widgets::centred(&mut c, &f.body, note, x, bottom, m.sub_px, m.sub_pitch, t.pal.subtitle, room) + m.sub_px;
    }
    if let Some(why) = why {
        bottom = widgets::paragraph(&mut c, t, f, bottom + m.dp(16.0), why);
    }
    let decrypt_progress = (cx.state.data == Data::Opening).then(|| decrypt_track(&mut c, t, bottom + m.dp(12.0)));
    let leave_cy = (m.h as f32 - m.dp(64.0)).max(bottom + m.dp(56.0));
    let leave = l.pick(if matches!(cx.state.data, Data::Open | Data::Mounted | Data::Erased) { texts::common::DONE } else { texts::decrypt::NOT_NOW });
    c.text_center(&f.heading, leave, x, leave_cy, m.row_title_px, t.pal.accent);
    out.push(Hit { rect: Rect::new(x - m.dp(80.0), leave_cy - m.dp(24.0), m.dp(160.0), m.dp(48.0)), action: Action::Skip });
    let height = (leave_cy + m.dp(48.0)).ceil() as u32;
    Frame { header: false, decrypt_progress, ..Frame::new(t, c.crop_height(height.max(m.h)), out, l.pick(texts::page::DECRYPT), 0.0) }
}

fn decrypt_track(canvas: &mut Canvas, theme: &Theme, y: f32) -> Rect {
    let metrics = &theme.m;
    let width = metrics.dp(192.0).min(metrics.w as f32 - 2.0 * metrics.margin);
    let track = Rect::new((metrics.w as f32 - width) / 2.0, y, width, metrics.dp(5.0));
    canvas.fill_round_rect(track.x, track.y, track.w, track.h, track.h / 2.0, theme.pal.track);
    track
}

fn decrypt_options(cx: &Ctx, canvas: &mut Canvas, hits: &mut Vec<Hit>, top: f32) -> f32 {
    let (theme, fonts, state) = (cx.t, cx.f, cx.state);
    let lang = state.lang;
    let mount = Row::new(lang.pick(crate::texts::ext::MOUNT_DATA))
        .trail(Trail::Switch(state.data.mounted()));
    let mut rows = vec![mount];
    if state.data_has_credential || state.remember_credential || matches!(state.data, Data::Locked { .. }) {
        rows.push(Row::new(lang.pick(crate::texts::ext::REMEMBER_PASSWORD))
            .trail(Trail::Switch(state.remember_credential)));
    }
    let card = widgets::list(canvas, theme, fonts, top, &rows);
    if state.data.can_toggle_mount() {
        hits.push(Hit { rect: card.rows[0], action: Action::ToggleDataMount });
    }
    if let Some(&rect) = card.rows.get(1) {
        hits.push(Hit { rect, action: Action::Toggle(Switch::RememberCredential) });
    }
    card.bottom
}

/// A user's own files wait on their screen lock: the control it is
/// answered with, which takes nothing while what was entered is checked.
fn code(cx: &Ctx, mut c: Canvas, user: u32, keys: Keys, checking: bool) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let m = &t.m;
    let x = m.w as f32 / 2.0;
    let mut out = Vec::new();
    let title = match (keys == Keys::Pattern, user) {
        (true, 0) => l.pick(texts::decrypt::DRAW_PATTERN).to_string(),
        (true, user) => texts::decrypt::draw_pattern_of(l, user),
        (false, 0) => l.pick(texts::decrypt::ENTER_LOCK).to_string(),
        (false, user) => texts::decrypt::enter_lock_of(l, user),
    };
    let note = l.pick(if checking { texts::decrypt::CHECKING } else { texts::decrypt::TO_SEE_FILES });
    let room = m.w as f32 - m.title_x * 2.0;
    let title_cy = m.dp(104.0);
    let more = widgets::centred(&mut c, &f.heading, &title, x, title_cy, m.dp(24.0), m.dp(TITLE_PITCH), t.pal.text, room);
    let note_cy = decrypt_options(cx, &mut c, &mut out, title_cy + more + m.dp(24.0)) + m.dp(22.0);
    let note_end = note_cy + widgets::centred(&mut c, &f.body, note, x, note_cy, m.sub_px, m.sub_pitch, t.pal.subtitle, room);
    let decrypt_progress = checking.then(|| decrypt_track(&mut c, t, note_end + m.dp(16.0)));
    let input_top = note_end + m.dp(29.0);
    let panel_height = match keys {
        Keys::Letters => widgets::keyboard_height(t),
        Keys::Digits => widgets::keypad_height(t),
        Keys::Pattern => m.dp(26.0),
    };
    let input_room = if keys == Keys::Pattern { m.dp(218.0) } else { m.dp(112.0) };
    let page_height = (m.h as f32).max((input_top + input_room + panel_height).ceil());
    let panel_top = page_height - panel_height;
    let mut pattern = None;
    match keys {
        Keys::Letters => {
            let caps = widgets::keyboard(&mut c, t, f, l, panel_top, s.layer, s.key_held(), l.pick(texts::page::DECRYPT));
            if !checking {
                out.extend(caps.into_iter().map(|(rect, cap)| Hit { rect, action: Action::Type(cap) }));
            }
        }
        Keys::Pattern => {
            let controls_top = panel_top - m.dp(66.0);
            let grid_top = input_top;
            let max_reach = m.dp(widgets::PATTERN_REACH_DP);
            let room = (controls_top - grid_top).min(m.w as f32 - 2.0 * m.margin);
            let span = m.dp(240.0).min((room - 2.0 * max_reach).max(m.dp(1.0)));
            let cy = grid_top + (controls_top - grid_top) / 2.0;
            widgets::pattern_lock(&mut c, t, x, cy, span, &s.pattern);
            if !checking {
                let radius = span / 2.0 + widgets::pattern_reach(t, span);
                out.push(Hit { rect: Rect::new(x - radius, cy - radius, radius * 2.0, radius * 2.0), action: Action::Pattern });
                pattern = Some((x, cy, span));
            }
        }
        Keys::Digits => {
            let caps = widgets::keypad(&mut c, t, f, l, panel_top, s.key_held());
            if !checking {
                out.extend(caps.into_iter().map(|(rect, cap)| Hit { rect, action: Action::Type(cap) }));
            }
        }
    }
    // The dots sit just above whatever types into them; a pattern is its
    // own showing of what has been drawn.
    if keys != Keys::Pattern {
        widgets::code_dots(&mut c, t, x, panel_top - m.dp(92.0), s.code.chars().count());
    }
    let skip_cy = panel_top - m.dp(34.0);
    c.text_center(&f.heading, l.pick(texts::decrypt::NOT_NOW), x, skip_cy, m.row_title_px, t.pal.accent);
    out.push(Hit { rect: Rect::new(x - m.dp(80.0), skip_cy - m.dp(24.0), m.dp(160.0), m.dp(48.0)), action: Action::Skip });
    Frame { header: false, pattern, decrypt_progress, ..Frame::new(t, c.crop_height(page_height as u32), out, l.pick(texts::page::DECRYPT), 0.0) }
}

/// Reboot target picker with a swipe-to-confirm control.
pub fn reboot(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = if s.raphael_boot_switch { long_page(cx) } else { page(cx) };
    let mut out = Vec::new();
    let top = t.m.content_top;
    let mut y = widgets::section_first(&mut c, t, f, top, l.pick(texts::reboot::TO));
    let rows = [reboot_selection_row(l, s.reboot)];
    let targets = widgets::list(&mut c, t, f, y, &rows);
    out.extend(hits(&targets.rows, &[Action::OpenChoice(crate::app::ChoiceMenu::Reboot)]));
    y = targets.bottom;
    if s.raphael_boot_switch {
        let entry = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(boot_switch_title(l))]);
        out.extend(hits(&entry.rows, &[Action::Open(Screen::BootSwitch)]));
        y = entry.bottom;
    }
    let (label, danger) = confirm_label(Confirm::Reboot, cx.state);
    let track = widgets::confirm(&mut c, t, f, y + t.m.dp(28.0), label, danger, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::Reboot) });
    Frame::new(t, if s.raphael_boot_switch { fit(c, t, track.y + track.h) } else { c }, out, l.pick(texts::page::REBOOT), top)
}

fn reboot_selection_row(lang: Lang, index: usize) -> Row<'static> {
    let (title, subtitle) = REBOOT_TARGETS[index];
    let row = Row::new(lang.pick(texts::reboot::TO)).trail(Trail::Value(lang.pick(title)));
    match subtitle {
        Some(subtitle) => row.subtitle(lang.pick(subtitle)),
        None => row,
    }
}

fn root_management(screen: Screen, cx: &Ctx) -> Frame {
    use crate::app::{RootProvider, RootTarget, ZygiskSetting};
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mut out = Vec::new();
    let modules = l.pick(crate::texts::ext::MODULES);
    let unknown = l.pick(crate::texts::ext::UNKNOWN);
    let yes = l.pick(crate::texts::ext::PRESENT);
    let no = l.pick(crate::texts::ext::ABSENT);

    let (title, bottom) = match screen {
        Screen::RootProvider(provider) => {
            let mut y = top;
            let ramdisk_val = |flag: Option<bool>| flag.map_or(unknown, |has| if has { yes } else { no });
            let managers_text = |list: &[String]| -> String {
                if !s.data.storage_open() {
                    l.pick(crate::texts::ext::DATA_LOCKED).into()
                } else if list.is_empty() {
                    l.pick(crate::texts::ext::NOT_INSTALLED).into()
                } else {
                    list.join(" · ")
                }
            };
            let setting_val = |setting: ZygiskSetting| match (s.data.storage_open(), setting) {
                (true, ZygiskSetting::Enabled) => l.pick(crate::texts::ext::ENABLED),
                (true, ZygiskSetting::Disabled) => l.pick(crate::texts::ext::DISABLED),
                (true, ZygiskSetting::NotConfigured) => l.pick(crate::texts::ext::NOT_CONFIGURED),
                (false, _) => l.pick(crate::texts::ext::DATA_LOCKED),
                _ => unknown,
            };

            // 1. Unified status card (same field order & visual rhythm for Magisk and KernelSU)
            let (mode_text, core_ver, ramdisk_flag, managers) = match provider {
                RootProvider::Magisk => {
                    let detected = s.root.provider_detected(RootProvider::Magisk);
                    let mode = if detected {
                        l.pick(crate::texts::ext::RAMDISK_PATCHED)
                    } else {
                        l.pick(crate::texts::ext::NOT_DETECTED)
                    };
                    let ver = if !detected {
                        "—".into()
                    } else {
                        s.root.magisk.patch_version.clone().unwrap_or_else(|| unknown.into())
                    };
                    (mode, ver, s.root.magisk.boot_ramdisk, managers_text(&s.root.magisk.managers))
                }
                RootProvider::KernelSu => {
                    let (built_in, lkm) = match s.root.target {
                        RootTarget::Android { ksu_ramdisk, ksu_kernel, .. } => (ksu_kernel, ksu_ramdisk),
                        _ => (false, false),
                    };
                    let mode = match (built_in, lkm) {
                        (true, true) => l.pick(crate::texts::ext::BUILTIN_AND_LKM),
                        (true, false) => l.pick(crate::texts::ext::BUILTIN_KERNEL),
                        (false, true) => l.pick(crate::texts::ext::LKM_MODE),
                        _ => l.pick(crate::texts::ext::NOT_DETECTED),
                    };
                    let ver = if !built_in && !lkm {
                        "—".into()
                    } else {
                        s.root.kernelsu_core_version().unwrap_or_else(|| unknown.into())
                    };
                    (mode, ver, s.root.kernelsu.boot_ramdisk, managers_text(&s.root.kernelsu.managers))
                }
            };

            let mut rows = vec![
                Row::new(l.pick(crate::texts::ext::INSTALL_MODE)).trail(Trail::Value(mode_text)),
                Row::new(l.pick(crate::texts::ext::CORE_VERSION)).trail(Trail::Value(&core_ver)),
                Row::new(l.pick(crate::texts::ext::BOOT_RAMDISK)).trail(Trail::Value(ramdisk_val(ramdisk_flag))),
            ];
            match provider {
                RootProvider::Magisk => {
                    rows.push(Row::new(l.pick(crate::texts::ext::SAVED_ZYGISK)).trail(Trail::Value(setting_val(s.root.magisk.zygisk))));
                    if s.data.storage_open() && matches!(s.root.magisk.denylist, ZygiskSetting::Enabled | ZygiskSetting::Disabled) {
                        rows.push(Row::new(l.pick(crate::texts::ext::DENYLIST_SETTING)).trail(Trail::Value(setting_val(s.root.magisk.denylist))));
                    }
                }
                RootProvider::KernelSu => {
                    let ksud_val = if !s.data.storage_open() {
                        l.pick(crate::texts::ext::DATA_LOCKED)
                    } else {
                        ramdisk_val(s.root.kernelsu.ksud_present)
                    };
                    rows.push(Row::new(l.pick(crate::texts::ext::KSUD_BINARY)).trail(Trail::Value(ksud_val)));
                }
            }
            rows.push(Row::new(l.pick(crate::texts::ext::MANAGER_VER)).subtitle(&managers).trail(Trail::None));
            y = widgets::list(&mut c, t, f, y, &rows).bottom;

            // 2. Unified official APK sync card
            let sync = l.pick(crate::texts::ext::SYNC_OFFICIAL_APK);
            let ready = s.can_sync_root();
            let note = if s.root.busy {
                l.pick(crate::texts::ext::WORKING)
            } else if !s.data.storage_open() {
                l.pick(crate::texts::ext::STORAGE_LOCKED)
            } else {
                l.pick(crate::texts::ext::WLAN_REQUIRED)
            };
            let sync_row = if ready { Row::new(sync) } else { Row::new(sync).subtitle(note).trail(Trail::None) };
            let list = widgets::list(&mut c, t, f, y + t.m.card_gap, &[sync_row]);
            if ready { out.extend(hits(&list.rows, &[Action::SyncRoot(provider)])); }
            y = list.bottom;
            if let Some((kind, version, name)) = &s.root.synced && *kind == provider {
                y = widgets::footnote(&mut c, t, f, y, &format!("{version} · {name}"));
            }

            // 3. Unified Boot patch / rollback section
            if provider == RootProvider::Magisk {
                let confirm = if s.can_restore_boot() { Some(Confirm::RestoreBoot) }
                    else if s.can_patch_boot() { Some(Confirm::PatchBoot) } else { None };
                if let Some(which) = confirm {
                    let note = if which == Confirm::RestoreBoot {
                        l.pick(crate::texts::ext::RESTORE_MATCHING_BOOT)
                    } else {
                        l.pick(crate::texts::ext::PATCH_BOOT_NOTE)
                    };
                    y = widgets::footnote(&mut c, t, f, y, note);
                    let (label, danger) = confirm_label(which, s);
                    let track = widgets::confirm(&mut c, t, f, y + t.m.card_gap, label, danger, s.confirm);
                    out.push(Hit { rect: track, action: Action::Confirm(which) });
                    y = track.y + track.h;
                } else {
                    let note = if s.root.busy {
                        l.pick(crate::texts::ext::WORKING)
                    } else if s.root.provider_detected(RootProvider::Magisk) {
                        if !s.data.storage_open() {
                            l.pick(crate::texts::ext::UNLOCK_CHECK_ROLLBACK)
                        } else {
                            l.pick(crate::texts::ext::NO_MATCHING_ROLLBACK)
                        }
                    } else if s.root.provider_detected(RootProvider::KernelSu) {
                        l.pick(crate::texts::ext::OTHER_ROOT_DETECTED)
                    } else if !s.data.storage_open() {
                        l.pick(crate::texts::ext::UNLOCK_TO_PATCH_BOOT)
                    } else {
                        l.pick(crate::texts::ext::DIRECT_PATCH_UNAVAIL)
                    };
                    y = widgets::footnote(&mut c, t, f, y, note);
                }
            } else {
                y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::DIRECT_PATCH_UNAVAIL));
            }
            (provider.name(), y)
        }
        _ => {
            let ksu_summary = if !s.root.android() {
                "—".into()
            } else if s.root.provider_detected(RootProvider::KernelSu) {
                s.root.kernelsu_core_version().unwrap_or_else(|| l.pick(crate::texts::ext::DETECTED).into())
            } else {
                l.pick(crate::texts::ext::NOT_DETECTED).into()
            };
            let magisk_summary = if !s.root.android() {
                "—".into()
            } else if s.root.provider_detected(RootProvider::Magisk) {
                s.root.magisk.patch_version.clone().unwrap_or_else(|| l.pick(crate::texts::ext::DETECTED).into())
            } else {
                l.pick(crate::texts::ext::NOT_DETECTED).into()
            };
            let count = s.root.modules.as_ref().map_or_else(|| "—".into(), |m| m.len().to_string());
            let android = s.root.android();
            let trail_for = |text| if android { Trail::Value(text) } else { Trail::Text(text) };
            let list = widgets::list(&mut c, t, f, top, &[
                Row::new("KernelSU").icon(SLATE, Icon::Shield).trail(trail_for(&ksu_summary)),
                Row::new("Magisk").icon(GREEN, Icon::Shield).trail(trail_for(&magisk_summary)),
                Row::new(modules).icon(PURPLE, Icon::Systems).trail(Trail::Value(&count)),
            ]);
            if s.root.android() {
                out.extend(hits(&list.rows, &[
                    Action::Open(Screen::RootProvider(RootProvider::KernelSu)),
                    Action::Open(Screen::RootProvider(RootProvider::Magisk)),
                ]));
            }
            out.push(Hit { rect: list.rows[2], action: Action::Open(Screen::RootModules) });
            let mut y = list.bottom;
            if !s.root.android() {
                y = widgets::footnote(&mut c, t, f, y, if s.root.busy {
                    l.pick(crate::texts::ext::CHECKING_BOOT)
                } else { l.pick(crate::texts::ext::NO_ANDROID_BOOT) });
            }
            y = auto_patch_rows(&mut c, cx, y, &mut out);
            ("Root", y)
        }
    };
    let button = (s.raphael_boot_switch && !s.root.busy).then_some((widgets::Glyph::Refresh, Action::ReadRoot));
    Frame { button, ..Frame::new(t, fit(c, t, bottom), out, title, top) }
}

fn root_modules(screen: Screen, cx: &Ctx) -> Frame {
    use crate::app::ModuleAction;
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let top = t.m.content_top;
    let locked = l.pick(crate::texts::ext::DATA_LOCKED);
    let busy = l.pick(crate::texts::ext::WORKING_MODULES);
    let status = |module: &crate::app::RootModule| {
        if module.invalid_markers { l.pick(crate::texts::ext::INVALID_FLAGS) }
        else if module.pending_removal { l.pick(crate::texts::ext::PENDING_REMOVAL) }
        else if module.disabled { l.pick(crate::texts::ext::MOD_DISABLED) }
        else { l.pick(crate::texts::ext::MOD_ENABLED) }
    };
    let selected = (screen == Screen::RootModule && s.data.storage_open()).then(|| s.selected_root_module()).flatten();
    let title = if screen == Screen::RootModules {
        std::borrow::Cow::Borrowed(l.pick(crate::texts::ext::MODULES))
    } else {
        selected.map_or_else(|| l.pick(crate::texts::ext::MODULE_DETAILS).into(), |module| module.title.clone().into())
    };

    let draw = |c: &mut Canvas, out: &mut Vec<Hit>| -> f32 {
        let command = |c: &mut Canvas, out: &mut Vec<Hit>, y, label, action| {
            let list = widgets::list(c, t, f, y, &[Row::new(label)]);
            out.extend(hits(&list.rows, &[action]));
            list.bottom
        };
        if !s.data.storage_open() {
            let y = widgets::footnote(c, t, f, top, locked);
            return command(c, out, y + t.m.card_gap, l.pick(crate::texts::ext::UNLOCK_DATA), Action::Open(Screen::Decrypt));
        }
        if screen == Screen::RootModules {
            let mut y = if s.root.busy { widgets::footnote(c, t, f, top, busy) + t.m.card_gap } else { top };
            if let Some(entries) = &s.root.modules && !entries.is_empty() {
                let titles: Vec<_> = entries.iter().map(|module| {
                    let mut chars = module.title.chars();
                    let mut title: String = chars.by_ref().take(120).collect();
                    if chars.next().is_some() { title.push('…'); }
                    title
                }).collect();
                let rows: Vec<_> = entries.iter().zip(&titles).map(|(module, title)| {
                    Row::new(title).subtitle(&module.id).trail(Trail::Value(status(module)))
                }).collect();
                let list = widgets::list(c, t, f, y, &rows);
                if !s.root.busy {
                    for (index, &rect) in list.rows.iter().enumerate() {
                        out.push(Hit { rect, action: Action::SelectRootModule(index) });
                    }
                }
                y = list.bottom;
            } else if !s.root.busy {
                y = widgets::footnote(c, t, f, y, if s.root.modules.is_some() {
                    l.pick(crate::texts::ext::NO_MODULES)
                } else { l.pick(crate::texts::ext::MODULE_DIR_UNAVAIL) });
            }
            return y;
        }
        let Some(module) = selected else {
            return widgets::footnote(c, t, f, top, l.pick(crate::texts::ext::MODULE_UNAVAIL));
        };
        let m = &t.m;
        let id_px = c.fitting(&f.body, &module.id, m.sub_px, m.w as f32 - m.title_x - m.margin);
        c.text_top(&f.body, &module.id, m.title_x, top, id_px, t.pal.subtitle, None);
        let mut y = top + m.sub_pitch;
        for (label, value) in [
            (l.pick(crate::texts::ext::VERSION), &module.version),
            (l.pick(crate::texts::ext::AUTHOR), &module.author),
        ] {
            if !value.is_empty() {
                y = widgets::footnote(c, t, f, y, &format!("{label}: {value}"));
            }
        }

        let enabled = !module.disabled;
        let change = ModuleAction::SetEnabled(!enabled);
        let row = Row::new(if enabled {
            l.pick(crate::texts::ext::MOD_ENABLED)
        } else { l.pick(crate::texts::ext::MOD_DISABLED) });
        let row = if module.invalid_markers { Row::new(status(module)).trail(Trail::None) }
            else { row.trail(Trail::Switch(enabled)) };
        let toggle = widgets::list(c, t, f, y + m.card_gap, &[row]);
        if s.can_change_root_module(module, change) {
            out.extend(hits(&toggle.rows, &[Action::SetRootModuleEnabled(!enabled)]));
        }
        let mut y = toggle.bottom;
        if module.staged {
            y = widgets::footnote(c, t, f, y, l.pick(crate::texts::ext::MODULE_PENDING_UPDATE));
        }
        if module.skip_mount {
            y = widgets::footnote(c, t, f, y, l.pick(crate::texts::ext::SKIP_MOUNT_ACTIVE));
        }
        y = widgets::paragraph_card(c, t, f, y + t.m.card_gap, if module.description.is_empty() {
            l.pick(crate::texts::ext::NO_DESCRIPTION)
        } else { &module.description });
        if s.root.busy {
            return widgets::footnote(c, t, f, y, busy);
        }
        if module.pending_removal {
            y = widgets::footnote(c, t, f, y, status(module));
            if s.can_change_root_module(module, ModuleAction::CancelRemoval) {
                return command(c, out, y + m.card_gap, l.pick(crate::texts::ext::CANCEL_REMOVAL), Action::CancelRootModuleRemoval);
            }
        } else if s.can_change_root_module(module, ModuleAction::Remove) {
            y = widgets::footnote(c, t, f, y, l.pick(crate::texts::ext::REMOVAL_NEXT_BOOT));
            let which = Confirm::RemoveRootModule;
            let (label, danger) = confirm_label(which, s);
            let track = widgets::confirm(c, t, f, y + m.card_gap, label, danger, s.confirm);
            out.push(Hit { rect: track, action: Action::Confirm(which) });
            return track.y + track.h;
        }
        y
    };
    // The list and module descriptions can be longer than a fixed-height scrolling page.
    let mut measure = Canvas::band(t.m.w, 0, 0..0, 0..0, t.pal.bg);
    let height = fitted(t, draw(&mut measure, &mut Vec::new()));
    let mut c = sheet(cx, height, t.pal.bg);
    let mut out = Vec::new();
    draw(&mut c, &mut out);
    let button = (s.data.storage_open() && !s.root.busy).then_some((widgets::Glyph::Refresh, Action::ReadRootModules));
    Frame { button, ..Frame::new(t, c, out, title, top) }
}

fn boot_switch_title(l: Lang) -> &'static str {
    l.pick(crate::texts::ext::SWITCH_TARGET_OS)
}

fn boot_switch(cx: &Ctx) -> Frame {
    if !cx.state.multi_android.supported {
        return boot_profiles(cx);
    }
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, multi_android_title(l));
    let mut out = Vec::new();
    let y = match &s.multi_android.groups {
        Some(Ok(groups)) if !groups.is_empty() => {
            let names: Vec<_> = groups.iter().map(|group| (multi_android_name(l, group), multi_android_detail(l, group))).collect();
            let rows: Vec<_> = names.iter().zip(groups).map(|((title, detail), group)| {
                let row = Row::new(title).icon(BLUE, Icon::Phone).subtitle(detail);
                if group.active { row.trail(Trail::Check(true)) } else { row }
            }).collect();
            let list = widgets::list(&mut c, t, f, y, &rows);
            let actions: Vec<_> = groups.iter().map(|group| Action::Open(Screen::MultiAndroidGroup(group.id))).collect();
            out.extend(hits(&list.rows, &actions));
            list.bottom
        }
        Some(Ok(_)) => widgets::footnote(&mut c, t, f, y, l.among(
            "尚未安装副系统。可在「安装 → 安装为副系统」创建。",
            "尚未安裝副系統。可在「安裝 → 安裝為副系統」建立。",
            "No secondary system is installed yet. Create one in Install → Install as secondary system.",
        )),
        Some(Err(error)) => widgets::footnote(&mut c, t, f, y, error),
        None => widgets::footnote(&mut c, t, f, y, l.among("正在读取多安卓系统", "正在讀取多 Android 系統", "Reading multi-Android systems")),
    };
    let y = widgets::section(&mut c, t, f, y, l.among("其他引导镜像", "其他引導映像", "Other boot images"));
    let row = Row::new(l.among("引导镜像配置", "引導映像設定", "Boot image profiles")).subtitle(l.among(
        "从镜像文件启动其他系统（高级）", "從映像檔案啟動其他系統（進階）", "Boot another system from image files (advanced)",
    ));
    let entry = widgets::list(&mut c, t, f, y, &[row]);
    out.extend(hits(&entry.rows, &[Action::Open(Screen::BootProfiles)]));
    Frame::new(t, fit(c, t, entry.bottom), out, boot_switch_title(l), top)
}

/// The boot image profiles: boot and dtbo written from image files on
/// storage, for systems that are not multi-Android groups.
fn boot_profiles(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let catalog = &s.boot_catalog;
    let mut c = sheet(cx, (t.m.h * 3).max(t.m.h + (catalog.profiles.len() as f32 * t.m.dp(112.0)).ceil() as u32), t.pal.bg);
    let top = t.m.content_top;
    let title = l.among("引导镜像配置", "引導映像設定", "Boot image profiles");
    let y = widgets::section_first(&mut c, t, f, top, title);
    let selected = s.boot_target.and_then(|i| catalog.profiles.get(i)).or_else(|| catalog.profiles.first());
    let row = Row::new(title);
    let rows = [match selected {
        Some(profile) => row.trail(Trail::Value(&profile.name)),
        None => row.subtitle(l.pick(crate::texts::ext::NO_BOOT_PROFILES)),
    }];
    let choices = widgets::list(&mut c, t, f, y, &rows);
    let mut out = if catalog.profiles.is_empty() { Vec::new() } else {
        hits(&choices.rows, &[Action::OpenChoice(ChoiceMenu::BootTarget)])
    };
    let mut y = choices.bottom;
    if !s.data.storage_open() {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::STORAGE_LOCKED));
    } else if s.boot_discovering {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::FINDING_BOOT_PROFILES));
    } else if catalog.profiles.is_empty() {
        let config = crate::app::SETBOOT_CONFIG;
        y = widgets::footnote(&mut c, t, f, y, &format!("{}: {config} / {BOOT_TARGET_FOLDER}",
            l.pick(crate::texts::ext::NO_BOOT_PROFILES)));
    }
    if let Some(profile) = s.boot_target.and_then(|i| catalog.profiles.get(i)) {
        let is_current = catalog.current.as_ref() == Some(&profile.name);
        let warning = if is_current {
            l.among("镜像一致时将直接启动当前系统。", "映像相符時將直接啟動目前的系統。", "If the images match, Recovery boots the current system directly.")
        } else if profile.with_dtbo {
            l.pick(crate::texts::ext::OVERWRITE_BOOT_DTBO)
        } else {
            l.pick(crate::texts::ext::OVERWRITE_BOOT_ONLY)
        };
        y = widgets::footnote(&mut c, t, f, y, warning);
        let (label, danger) = if is_current {
            (l.among("滑动启动当前系统", "滑動啟動目前的系統", "Slide to boot the current system"), false)
        } else {
            confirm_label(Confirm::BootSwitch, s)
        };
        let track = widgets::confirm(&mut c, t, f, y + t.m.card_gap, label, danger, s.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::BootSwitch) });
        y = track.y + track.h;
    }
    Frame::new(t, fit(c, t, y), out, title, top)
}

fn multi_android_title(lang: Lang) -> &'static str {
    lang.among("多安卓系统", "多 Android 系統", "Multi-Android")
}

fn multi_android_data_size(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
}

fn multi_android_slot(slot: u8) -> String {
    format!("_{}", char::from(b'a' + slot))
}

fn multi_android_name(lang: Lang, group: &crate::app::MultiAndroidGroup) -> String {
    if !group.label.is_empty() {
        return group.label.clone();
    }
    if group.primary {
        return lang.among("主系统", "主系統", "Primary system").into();
    }
    format!("{} {}", lang.among("副系统", "副系統", "Secondary system"), multi_android_slot(group.slot))
}

fn multi_android_detail(lang: Lang, group: &crate::app::MultiAndroidGroup) -> String {
    format!("{} · {} · {}", multi_android_slot(group.slot), multi_android_group_name(lang, group), multi_android_data_size(group.data_bytes))
}

fn multi_android_label_title(lang: Lang) -> &'static str {
    lang.among("系统标签", "系統標籤", "System label")
}

fn multi_android_group_name(lang: Lang, group: &crate::app::MultiAndroidGroup) -> &'static str {
    if !group.ready {
        lang.among("不完整", "不完整", "Incomplete")
    } else if group.active {
        lang.among("已选为启动目标", "已選為啟動目標", "Selected for boot")
    } else {
        lang.among("可切换", "可切換", "Available")
    }
}

fn multi_android_group(cx: &Ctx, id: [u8; 16]) -> Frame {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let group = cx.state.multi_android.groups.as_ref().and_then(|groups| groups.as_ref().ok())
        .and_then(|groups| groups.iter().find(|group| group.id == id));
    let mut out = Vec::new();
    let bottom = if let Some(group) = group {
        let title = multi_android_name(lang, group);
        let data = multi_android_detail(lang, group);
        let header = [Row::new(&title).icon(BLUE, Icon::Phone).subtitle(&data).trail(Trail::None)];
        let list = widgets::list(&mut canvas, theme, fonts, top, &header);
        if !cx.state.multi_android.managed {
            widgets::footnote(&mut canvas, theme, fonts, list.bottom, lang.among(
                "未找到可管理的多安卓系统记录。",
                "找不到可管理的多 Android 系統記錄。",
                "No managed multi-Android record was found.",
            ))
        } else {
            let mut bottom = list.bottom;
            if !group.active && group.ready {
                if group.may_restore_recovery {
                    bottom = widgets::footnote(&mut canvas, theme, fonts, bottom + theme.m.card_gap, lang.among(
                        "该 ROM 含原厂 Recovery 恢复组件，启动后可能覆盖 Skyward。切换前请确认可以重新刷入 Skyward。",
                        "此 ROM 含原廠 Recovery 還原元件，啟動後可能覆蓋 Skyward。切換前請確認可以重新刷入 Skyward。",
                        "This ROM may restore stock Recovery and overwrite Skyward on boot. Verify that you can reflash Skyward before switching.",
                    ));
                }
                let (label, danger) = confirm_label(Confirm::MultiAndroidManage(false), cx.state);
                let track = widgets::confirm(&mut canvas, theme, fonts, bottom + theme.m.card_gap, label, danger, cx.state.confirm);
                out.push(Hit { rect: track, action: Action::Confirm(Confirm::MultiAndroidManage(false)) });
                bottom = track.y + track.h;
            } else if !group.active {
                bottom = widgets::footnote(&mut canvas, theme, fonts, bottom + theme.m.card_gap, lang.among(
                    "系统镜像不完整，请更新或重新安装此系统。",
                    "系統映像不完整，請更新或重新安裝此系統。",
                    "System images are incomplete. Update or reinstall this system.",
                ));
            }
            let label_value = if group.label.is_empty() { title.clone() } else { group.label.clone() };
            let files_hint = if group.primary {
                lang.among("主系统的内部存储", "主系統的內部儲存空間", "The primary system's internal storage").to_owned()
            } else {
                format!("{} · {}", multi_android_folder(group.slot), lang.among("系统文件", "系統檔案", "system files"))
            };
            let mut rows = vec![
                Row::new(lang.among("系统标签", "系統標籤", "System label")).subtitle(&label_value),
                Row::new(lang.among("文件管理", "檔案管理", "File manager")).icon(BLUE, Icon::Folder).subtitle(&files_hint),
            ];
            let mut actions = vec![Action::EditMultiAndroidLabel(Some(group.id)), Action::BrowseGroupFiles(group.id)];
            if !group.active && !group.primary {
                rows.push(Row::new(lang.among("更新系统", "更新系統", "Update system")).icon(GREEN, Icon::Install)
                    .subtitle(lang.among("完整 ROM 镜像包或静态 OTA", "完整 ROM 映像套件或靜態 OTA", "Full ROM image ZIP or static OTA")));
                actions.push(Action::ChooseMultiAndroidUpdate(group.id));
            }
            let options = widgets::list(&mut canvas, theme, fonts, bottom + theme.m.card_gap, &rows);
            out.extend(hits(&options.rows, &actions));
            bottom = options.bottom;
            if !group.active && !group.primary {
                bottom = widgets::footnote(&mut canvas, theme, fonts, bottom + theme.m.card_gap, lang.among(
                    "删除会永久清除该系统的全部文件与数据，不影响其他系统。",
                    "刪除會永久清除該系統的全部檔案與資料，不影響其他系統。",
                    "Deleting permanently removes this system's files and data and leaves other systems alone.",
                ));
                let (label, danger) = confirm_label(Confirm::MultiAndroidManage(true), cx.state);
                let track = widgets::confirm(&mut canvas, theme, fonts, bottom + theme.m.card_gap, label, danger, cx.state.confirm);
                out.push(Hit { rect: track, action: Action::Confirm(Confirm::MultiAndroidManage(true)) });
                bottom = track.y + track.h;
            }
            bottom
        }
    } else {
        widgets::footnote(&mut canvas, theme, fonts, top, lang.among("分区组当前不可用", "分割區群組目前無法使用", "Partition group unavailable"))
    };
    Frame::new(theme, fit(canvas, theme, bottom), out, multi_android_title(lang), top)
}

fn multi_android_work(cx: &Ctx) -> Frame {
    use crate::app::{FirmwareChoice, MultiAndroidAction, MultiAndroidProgress};
    let (theme, fonts, lang, multi) = (cx.t, cx.f, cx.state.lang, &cx.state.multi_android);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let message = match &multi.work {
        None => match multi.progress {
            MultiAndroidProgress::CheckData => lang.among("正在检查主系统 Data", "正在檢查主系統 Data", "Checking primary Data"),
            MultiAndroidProgress::Stage(0) => match multi.action {
                MultiAndroidAction::Switch => lang.among("正在检查引导分区", "正在檢查引導分割區", "Checking the boot partitions"),
                MultiAndroidAction::Delete => lang.among("正在准备删除", "正在準備刪除", "Preparing to delete"),
                _ => lang.among("正在检查 ROM 与组布局", "正在檢查 ROM 與群組配置", "Checking the ROM and group layout"),
            },
            MultiAndroidProgress::Stage(1) => match multi.action {
                MultiAndroidAction::Switch => lang.among("正在准备引导镜像", "正在準備引導映像", "Preparing the boot images"),
                MultiAndroidAction::Delete => lang.among("正在删除副系统文件", "正在刪除副系統檔案", "Deleting the system's files"),
                _ => lang.among("正在主 Data 上分配组文件", "正在主 Data 上配置群組檔案", "Allocating the group's files on primary Data"),
            },
            MultiAndroidProgress::Stage(2) | MultiAndroidProgress::Image { .. } => match multi.action {
                MultiAndroidAction::Switch => lang.among("正在校验引导分区", "正在驗證引導分割區", "Verifying the boot partitions"),
                MultiAndroidAction::Delete => lang.among("正在删除副系统文件", "正在刪除副系統檔案", "Deleting the system's files"),
                _ => lang.among("正在准备并校验组分区", "正在準備並驗證群組分割區", "Preparing and verifying the group's partitions"),
            },
            MultiAndroidProgress::Stage(3) => match multi.action {
                MultiAndroidAction::Delete => lang.among("正在清理多安卓记录", "正在清理多 Android 記錄", "Cleaning up the multi-Android record"),
                _ => lang.among("正在写入系统引导镜像", "正在寫入系統引導映像", "Writing the system's boot images"),
            },
            MultiAndroidProgress::Stage(4) => lang.among("校验完成", "驗證完成", "Verification complete"),
            _ => lang.among("正在准备", "正在準備", "Preparing"),
        },
        Some(Err(error)) => error.as_str(),
        Some(Ok(())) if multi.restart => match multi.action {
            MultiAndroidAction::Switch => lang.among("切换未完成，重启 Recovery 以继续", "切換未完成，重新啟動 Recovery 以繼續", "The switch did not finish; restart Recovery to continue"),
            _ => lang.among("重启 Recovery 以核验并完成操作", "重新啟動 Recovery 以核驗並完成操作", "Restart Recovery to verify and finish"),
        },
        Some(Ok(())) => match multi.action {
            MultiAndroidAction::Switch => lang.among("启动目标已更新，即将重启", "啟動目標已更新，即將重新啟動", "Boot target updated. Restarting"),
            MultiAndroidAction::Delete => lang.among("副系统已删除", "副系統已刪除", "Secondary system deleted"),
            MultiAndroidAction::Update if multi.switch_after =>
                lang.among("副系统已更新并设为启动系统，即将重启", "副系統已更新並設為啟動系統，即將重新啟動", "Secondary system updated and set to start. Restarting now"),
            MultiAndroidAction::Update => lang.among("副系统已更新", "副系統已更新", "Secondary system updated"),
            MultiAndroidAction::Install if multi.switch_after =>
                lang.among("副系统已安装并设为启动系统", "副系統已安裝並設為啟動系統", "Secondary system installed and set to start"),
            MultiAndroidAction::Install => lang.among("副系统已安装", "副系統已安裝", "Secondary system installed"),
        },
    };
    let mut bottom = match (&multi.work, multi.progress) {
        (Some(Err(_)), MultiAndroidProgress::CheckData) => widgets::footnote(&mut canvas, theme, fonts, top, lang.among(
            "主系统 Data 检查失败。如果日志提示文件系统错误，请先备份 Data，再到「文件系统 → Data → 修复」处理后重试。",
            "主系統 Data 檢查失敗。如果記錄顯示檔案系統錯誤，請先備份 Data，再到「檔案系統 → Data → 修復」處理後重試。",
            "Primary Data check failed. If the log reports filesystem errors, back up Data, then use Filesystems → Data → Repair and retry.",
        )),
        (None, MultiAndroidProgress::Image { name, index, total }) => {
            let detail = format!("{name} · {} / {total}", index + 1);
            widgets::progress_card(&mut canvas, theme, fonts, top, message, &detail, Some(index as f32 / total as f32))
        }
        _ => widgets::footnote(&mut canvas, theme, fonts, top, message),
    };
    let mut out = Vec::new();
    bottom = multi_android_firmware_card(&mut canvas, cx, bottom, &mut out);
    let choosing_firmware = matches!(multi.firmware, FirmwareChoice::Pending(_) | FirmwareChoice::Working { .. });
    if multi.restart && !choosing_firmware {
        let row = Row::new(lang.among("重启到 Recovery", "重啟至 Recovery", "Restart Recovery"));
        let list = widgets::list(&mut canvas, theme, fonts, bottom, &[row]);
        out.extend(hits(&list.rows, &[Action::RestartMultiAndroid]));
        bottom = list.bottom;
    } else if matches!(multi.work, Some(Ok(()))) && !choosing_firmware {
        if multi.switch_after && multi.action != MultiAndroidAction::Delete {
            let row = Row::new(lang.pick(texts::installed::REBOOT_TO_SYSTEM));
            let list = widgets::list(&mut canvas, theme, fonts, bottom, &[row]);
            out.extend(hits(&list.rows, &[Action::RebootTo(Target::System)]));
            bottom = list.bottom;
        } else {
            let row = Row::new(lang.among("完成", "完成", "Done"));
            let list = widgets::list(&mut canvas, theme, fonts, bottom, &[row]);
            out.extend(hits(&list.rows, &[Action::Back]));
            bottom = list.bottom;
        }
    }
    let mut rows = None;
    bottom = script_output(&mut canvas, cx, bottom, &multi.output, &mut rows);
    Frame { rows, ..Frame::new(theme, fit(canvas, theme, bottom), out, multi_android_title(lang), top) }
}

/// The firmware a secondary system's installer changed, and the choice to
/// write it to the shared partitions or drop it.
fn multi_android_firmware_card(canvas: &mut Canvas, cx: &Ctx, bottom: f32, out: &mut Vec<Hit>) -> f32 {
    use crate::app::FirmwareChoice;
    let (theme, fonts, lang, multi) = (cx.t, cx.f, cx.state.lang, &cx.state.multi_android);
    let note = |text: &str, canvas: &mut Canvas| widgets::footnote(canvas, theme, fonts, bottom, text);
    match &multi.firmware {
        FirmwareChoice::None => bottom,
        FirmwareChoice::Working { apply: true } => note(lang.among("正在备份并写入固件，请勿断电", "正在備份並寫入韌體，請勿斷電", "Backing up and writing firmware. Keep the phone powered."), canvas),
        FirmwareChoice::Working { apply: false } => note(lang.among("正在丢弃固件", "正在捨棄韌體", "Discarding firmware"), canvas),
        FirmwareChoice::Written => note(lang.among("固件已写入并回读校验，旧固件已备份。", "韌體已寫入並回讀驗證，舊韌體已備份。", "Firmware written and verified. The old firmware was backed up."), canvas),
        FirmwareChoice::Dropped => note(lang.among("未写入固件，副系统将使用当前固件。", "未寫入韌體，副系統將使用目前韌體。", "Firmware not written. The secondary uses the current firmware."), canvas),
        FirmwareChoice::Failed(error) => {
            let bottom = note(lang.among("固件写入失败，日志中有备份位置。", "韌體寫入失敗，記錄中有備份位置。", "Firmware write failed. The log names the backup."), canvas);
            widgets::paragraph_card(canvas, theme, fonts, bottom + theme.m.card_gap, error)
        }
        FirmwareChoice::Pending(parts) if matches!(multi.work, Some(Ok(()))) => {
            let mut bottom = widgets::section(canvas, theme, fonts, bottom, lang.among("刷机包修改的共享固件", "刷機包修改的共用韌體", "Shared firmware changed by the ZIP"));
            let sizes: Vec<_> = parts.iter().map(|part| format!("{} KiB", part.bytes.div_ceil(1024))).collect();
            let rows: Vec<_> = parts.iter().zip(&sizes).map(|(part, size)| {
                let row = Row::new(&part.name).trail(Trail::Text(size));
                if part.boot_chain { row.subtitle(lang.among("引导链", "開機鏈", "Boot chain")) } else { row }
            }).collect();
            bottom = widgets::list(canvas, theme, fonts, bottom, &rows).bottom;
            let warning = if parts.iter().any(|part| part.boot_chain) {
                lang.among(
                    "这些分区由所有系统共用。写入后主系统也会使用新固件。引导链固件不匹配可能导致无法进入 Fastboot 和 Recovery，只能用 9008 救砖。写入前会备份旧固件。",
                    "這些分割區由所有系統共用。寫入後主系統也會使用新韌體。開機鏈韌體不相符可能導致無法進入 Fastboot 與 Recovery，只能用 9008 救磚。寫入前會備份舊韌體。",
                    "Every system shares these partitions, so the primary system will use the new firmware too. Mismatched boot-chain firmware can lock out Fastboot and Recovery, leaving only EDL. The old firmware is backed up first.")
            } else {
                lang.among(
                    "这些分区由所有系统共用。写入后主系统也会使用新固件。写入前会备份旧固件。",
                    "這些分割區由所有系統共用。寫入後主系統也會使用新韌體。寫入前會備份舊韌體。",
                    "Every system shares these partitions, so the primary system will use the new firmware too. The old firmware is backed up first.")
            };
            bottom = widgets::footnote(canvas, theme, fonts, bottom, warning);
            let (label, danger) = confirm_label(Confirm::MultiAndroidFirmware, cx.state);
            let track = widgets::confirm(canvas, theme, fonts, bottom + theme.m.card_gap, label, danger, cx.state.confirm);
            out.push(Hit { rect: track, action: Action::Confirm(Confirm::MultiAndroidFirmware) });
            bottom = track.y + track.h;
            let skip = Row::new(lang.among("不写入，使用当前固件", "不寫入，使用目前韌體", "Don't write, keep current firmware"));
            let list = widgets::list(canvas, theme, fonts, bottom + theme.m.card_gap, &[skip]);
            out.extend(hits(&list.rows, &[Action::DropMultiAndroidFirmware]));
            list.bottom
        }
        FirmwareChoice::Pending(_) => bottom,
    }
}

fn multi_android_label(cx: &Ctx) -> Frame {
    let (theme, fonts, state, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = page(cx);
    let mut out = Vec::new();
    let top = theme.m.content_top;
    let (bottom, caret, touch) = widgets::line_field(&mut canvas, theme, fonts, top, &state.new_name);
    let note = lang.among("留空以使用默认名称", "留空以使用預設名稱", "Leave empty to use the default name");
    widgets::footnote(&mut canvas, theme, fonts, bottom, note);
    keyboard_hits(&mut canvas, theme, fonts, state, lang.pick(texts::common::DONE), &mut out);
    Frame { caret: Some(caret), edit_lines: vec![(LineTarget::Rename, touch)],
        ..Frame::new(theme, canvas, out, multi_android_label_title(lang), top) }
}

fn partition_layout(cx: &Ctx) -> Frame {
    let (theme, fonts, state, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let title = lang.pick(crate::texts::ext::PARTITION_LAYOUT);
    let mut bottom = widgets::section_first(&mut canvas, theme, fonts, top, lang.pick(crate::texts::ext::LAYOUT_AFTER));
    let selected_layout = state.layout_target.or(state.raphael_layout).unwrap_or(false);
    let selected_name = if selected_layout { lang.pick(crate::texts::ext::DYNAMIC_PARTS) } else { lang.pick(crate::texts::ext::STATIC_PARTS) };
    let rows = [Row::new(lang.pick(crate::texts::ext::LAYOUT_AFTER)).trail(Trail::Value(selected_name))];
    let choices = widgets::list(&mut canvas, theme, fonts, bottom, &rows);
    let mut actions = hits(&choices.rows, &[Action::OpenChoice(crate::app::ChoiceMenu::LayoutTarget)]);
    bottom = choices.bottom;
    if state.offers(Screen::PartitionSizes) && let Some(sizes) = state.selected_layout_sizes() {
        let detail = format!("System {} · Vendor {} · CUST {}", layout_size(sizes[0]), layout_size(sizes[1]), layout_size(sizes[2]));
        let row = Row::new(partition_sizes_title(lang)).subtitle(&detail);
        let options = widgets::list(&mut canvas, theme, fonts, bottom + theme.m.card_gap, &[row]);
        actions.extend(hits(&options.rows, &[Action::Open(Screen::PartitionSizes)]));
        bottom = options.bottom;
    }
    let resize = state.layout_size_target.is_some();
    if state.layout_target.is_some() || resize {
        let warning = if resize {
            lang.pick(crate::texts::ext::REPARTITION_WARNING)
        } else { lang.pick(crate::texts::ext::SWITCH_LAYOUT_WARNING) };
        bottom = widgets::paragraph(&mut canvas, theme, fonts, bottom + theme.m.card_gap, warning);
        let (label, danger) = confirm_label(Confirm::SwitchLayout, state);
        let track = widgets::confirm(&mut canvas, theme, fonts, bottom + theme.m.dp(28.0), label, danger, state.confirm);
        actions.push(Hit { rect: track, action: Action::Confirm(Confirm::SwitchLayout) });
        bottom = track.y + track.h;
    }
    Frame::new(theme, fit(canvas, theme, bottom), actions, title, top)
}

fn layout_size(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    if bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes % GIB == GIB / 2 {
        format!("{}.5 GiB", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    }
}

fn partition_sizes_title(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::PHYSICAL_CAPACITY_OPT)
}

fn partition_sizes(cx: &Ctx) -> Frame {
    let (theme, fonts, state, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let mut bottom = top;
    let mut actions = Vec::new();
    if let (Some(capacities), Some(selected)) = (&state.layout_sizes, state.selected_layout_sizes()) {
        let labels: Vec<_> = selected.into_iter().map(layout_size).collect();
        let rows: Vec<_> = ["System", "Vendor", "CUST"].into_iter().zip(&labels)
            .map(|(name, value)| Row::new(name).trail(Trail::Value(value))).collect();
        let options = widgets::list(&mut canvas, theme, fonts, top, &rows);
        actions.extend(options.rows.iter().enumerate().map(|(index, &rect)| Hit {
            rect, action: Action::OpenChoice(crate::app::ChoiceMenu::LayoutSize(index)),
        }));
        bottom = options.bottom;
        if capacities.available.is_empty() {
            bottom = widgets::footnote(&mut canvas, theme, fonts, bottom, lang.pick(crate::texts::ext::UNAVAILABLE));
        }
    }
    Frame::new(theme, fit(canvas, theme, bottom), actions, partition_sizes_title(lang), top)
}

fn auto_patch_rows(c: &mut Canvas, cx: &Ctx, y: f32, out: &mut Vec<Hit>) -> f32 {
    let (s, l) = (cx.state, cx.state.lang);
    let y = widgets::section(c, cx.t, cx.f, y, l.pick(crate::texts::ext::PATCH_AFTER_INSTALL));
    let list = widgets::list(c, cx.t, cx.f, y, &[
        Row::new(l.pick(crate::texts::ext::OFF)).trail(Trail::Check(!s.root.patch_after_install)),
        Row::new("Magisk").trail(Trail::Check(s.root.patch_after_install)),
        Row::new("KernelSU").trail(Trail::Text(l.pick(crate::texts::ext::UNAVAILABLE))),
    ]);
    if s.can_select_auto_patch() {
        out.extend(hits(&list.rows[..2], &[Action::AutoPatchMagisk(false), Action::AutoPatchMagisk(true)]));
    }
    list.bottom
}

fn auto_patch_menu(cx: &Ctx) -> Popup {
    let lang = cx.state.lang;
    let selected = cx.state.root.patch_after_install;
    let unavailable = format!("KernelSU · {}", lang.pick(crate::texts::ext::UNAVAILABLE));
    let options = [
        (lang.pick(crate::texts::ext::OFF), Some(Action::AutoPatchMagisk(false)), !selected),
        ("Magisk", Some(Action::AutoPatchMagisk(true)), selected),
        (unavailable.as_str(), None, false),
    ];
    options_menu(
        cx, &[&options], Some(lang.pick(crate::texts::ext::PATCH_AFTER_INSTALL)), Action::CloseAutoPatchMenu,
    )
}

/// Installing, opened from the home page: the system on the phone now, and
/// where a package can come from.
pub fn install(cx: &Ctx) -> Frame {
    let (t, f, i, l) = (cx.t, cx.f, cx.info, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mut facts = Vec::new();
    if let Some(v) = &i.os_display_version {
        facts.push((l.pick(texts::install::CURRENT_SYSTEM), v.clone()));
    }
    if let Some(p) = &i.security_patch {
        facts.push((l.pick(texts::install::SECURITY_PATCH), fmt::patch(l, p)));
    }
    let ways = l.pick(texts::install::WAYS);
    let y = if facts.is_empty() {
        widgets::section_first(&mut c, t, f, top, ways)
    } else {
        let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::common::THIS_PHONE));
        let y = widgets::info_card(&mut c, t, f, y, &facts);
        widgets::section(&mut c, t, f, y, ways)
    };
    let mut rows = Vec::new();
    // Internal storage opens with the data partition, which the decrypt
    // page opens or tells why it does not.
    let data = &cx.state.data;
    let (storage, from_storage) = if data.storage_open() {
        (texts::install::CHOOSE_IN_STORAGE, Action::Open(Screen::Choose(Place::Storage)))
    } else if *data == Data::Erased {
        (texts::data::ERASED, Action::Open(Screen::Decrypt))
    } else {
        (texts::decrypt::NEEDED, Action::Open(Screen::Decrypt))
    };
    // The drive's page waits for one to be plugged in, and says why one
    // that is cannot be read.
    let usb = match &cx.state.usb_drive {
        Some(UsbDrive::Shown) => texts::install::CHOOSE_ON_USB_DRIVE,
        Some(UsbDrive::Unreadable(_)) => texts::usb_drive::UNREADABLE,
        None => texts::usb_drive::WANTED,
    };
    rows.push(Row::new(install_title(l, Source::File(Place::Storage))).icon(BLUE, Icon::Phone).subtitle(l.pick(storage)));
    rows.push(Row::new(install_title(l, Source::File(Place::UsbDrive))).icon(PURPLE, Icon::UsbDrive).subtitle(l.pick(usb)));
    let sideload = l.pick(texts::install::SIDELOAD);
    rows.push(Row::new(install_title(l, Source::Computer)).icon(GREEN, Icon::Usb).subtitle(sideload));
    let methods = widgets::list(&mut c, t, f, y, &rows);
    let from_usb = Action::Open(Screen::Choose(Place::UsbDrive));
    let mut out = hits(&methods.rows, &[from_storage, from_usb, Action::Sideload]);
    let mut y = widgets::footnote(&mut c, t, f, methods.bottom, install_description(cx.state));
    if cx.state.multi_android.supported {
        y = widgets::section(&mut c, t, f, y, multi_android_title(l));
        let row = Row::new(l.among("安装为副系统", "安裝為副系統", "Install as secondary system")).icon(BLUE, Icon::Phone);
        let entry = widgets::list(&mut c, t, f, y, &[row]);
        out.extend(hits(&entry.rows, &[Action::Open(Screen::MultiAndroidSource)]));
        y = entry.bottom;
    }
    let can_patch = cx.state.can_select_auto_patch();
    Frame {
        button: can_patch.then_some((widgets::Glyph::More, Action::AutoPatchMenu)),
        ..Frame::new(t, fit(c, t, y), out, l.pick(texts::page::INSTALL), top)
    }
}

fn multi_android_source(cx: &Ctx) -> Frame {
    let (theme, fonts, state, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let y = widgets::section_first(&mut canvas, theme, fonts, top, lang.among("选择 ROM 包", "選擇 ROM 套件", "Choose ROM package"));
    let storage_open = state.data.storage_open();
    let storage = if storage_open { Action::Open(Screen::Choose(Place::Storage)) } else { Action::Open(Screen::Decrypt) };
    let storage_row = Row::new(place_name(lang, Place::Storage)).icon(BLUE, Icon::Phone);
    let rows = [
        if storage_open { storage_row } else { storage_row.subtitle(lang.pick(texts::decrypt::NEEDED)) },
        Row::new(place_name(lang, Place::UsbDrive)).icon(PURPLE, Icon::UsbDrive),
    ];
    let sources = widgets::list(&mut canvas, theme, fonts, y, &rows);
    let out = hits(&sources.rows, &[storage, Action::Open(Screen::Choose(Place::UsbDrive))]);
    Frame::new(theme, fit(canvas, theme, sources.bottom), out, multi_android_title(lang), top)
}

fn multi_android_backing_label(lang: Lang, gib: Option<u64>) -> String {
    match gib {
        Some(gib) => format!("{gib} GiB"),
        None => lang.among("跟随刷机包", "跟隨刷機包", "Follow the ROM").to_owned(),
    }
}

fn multi_android_plan(cx: &Ctx) -> Frame {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let multi = &cx.state.multi_android;
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let mut bottom = top;
    let mut out = Vec::new();
    if let Some(package) = &multi.package {
        let name = Path::new(&package.path).file_name().and_then(|name| name.to_str()).unwrap_or(&package.path);
        let row = Row::new(name).icon(GREEN, Icon::Install).subtitle(place_name(lang, package.place)).trail(Trail::None);
        bottom = widgets::list(&mut canvas, theme, fonts, bottom, &[row]).bottom;
    }
    let fallback = lang.among("默认名称", "預設名稱", "Default name");
    let label = if multi.options.label.is_empty() { fallback } else { &multi.options.label };
    let choices = [
        Row::new(multi_android_label_title(lang)).subtitle(label),
        Row::new(lang.among("安装完成后切换为目标系统", "安裝完成後切換至目標系統", "Set target as boot system after installation"))
            .trail(Trail::Switch(multi.options.activate)),
    ];
    let options = widgets::list(&mut canvas, theme, fonts, bottom + theme.m.card_gap, &choices);
    out.extend(hits(&options.rows, &[Action::EditMultiAndroidLabel(None), Action::ToggleMultiAndroidActivate]));
    bottom = options.bottom;
    if multi.update_target.is_some() {
        let (label, danger) = confirm_label(Confirm::MultiAndroidUpdate, cx.state);
        let track = widgets::confirm(&mut canvas, theme, fonts, bottom + theme.m.card_gap, label, danger, cx.state.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::MultiAndroidUpdate) });
        return Frame::new(theme, fit(canvas, theme, track.y + track.h), out, multi_android_title(lang), top);
    }
    bottom = widgets::section(&mut canvas, theme, fonts, bottom, lang.among("副系统分区容量", "副系統分割區容量", "Secondary partition sizes"));
    let backing = multi.options.backing.map(|bytes| multi_android_backing_label(lang, bytes.map(|bytes| bytes >> 30)));
    let sizes = [
        Row::new("System").subtitle(lang.among("容量不足时刷机脚本会报错", "容量不足時刷機指令碼會報錯", "ROM installers stop when it is too small"))
            .trail(Trail::Choice(&backing[0])),
        Row::new("Vendor").trail(Trail::Choice(&backing[1])),
    ];
    let pending = multi.data_gib.is_some() && multi.capacity.is_none();
    let backing_rows = widgets::list(&mut canvas, theme, fonts, bottom, &sizes);
    if !pending {
        out.extend(hits(&backing_rows.rows, &[Action::OpenChoice(ChoiceMenu::MultiAndroidBacking(0)), Action::OpenChoice(ChoiceMenu::MultiAndroidBacking(1))]));
    }
    bottom = backing_rows.bottom + theme.m.card_gap;
    bottom = widgets::section(&mut canvas, theme, fonts, bottom, lang.among("副系统 Data 容量", "副系統 Data 容量", "Secondary Data capacity"));
    let sizes = MULTI_ANDROID_CAPACITIES.map(|gib| format!("{gib} GiB"));
    let rows: Vec<_> = sizes.iter().zip(MULTI_ANDROID_CAPACITIES).map(|(label, gib)| {
        Row::new(label).trail(Trail::Check(multi.data_gib == Some(gib)))
    }).collect();
    let choices = widgets::list(&mut canvas, theme, fonts, bottom, &rows);
    bottom = choices.bottom;
    if !pending {
        out.extend(hits(&choices.rows, &MULTI_ANDROID_CAPACITIES.map(Action::MultiAndroidCapacity)));
    }
    match &multi.capacity {
        Some(Ok(plan)) => {
            let before = multi_android_data_size(plan.primary_free_before);
            let after = multi_android_data_size(plan.primary_free_after);
            let facts = [
                (lang.among("目标分区组", "目標分割區群組", "Target group"), multi_android_slot(plan.slot)),
                (lang.among("Data 可用空间", "Data 可用空間", "Data free space"), format!("{before} → {after}")),
                ("System / Vendor", format!("{} / {}", multi_android_data_size(plan.system_bytes), multi_android_data_size(plan.vendor_bytes))),
                (lang.among("预计占用", "預計佔用", "Estimated space used"), multi_android_data_size(plan.group_bytes)),
                (lang.among("安装方式", "安裝方式", "Method"), lang.among(
                    if plan.script { "运行刷机包脚本" } else { "直接写入镜像" },
                    if plan.script { "執行刷機包指令碼" } else { "直接寫入映像" },
                    if plan.script { "Run the ZIP installer" } else { "Write images directly" }).to_owned()),
            ];
            bottom = widgets::info_card(&mut canvas, theme, fonts, bottom, &facts);
            if !plan.notes.is_empty() {
                bottom = widgets::paragraph_card(&mut canvas, theme, fonts, bottom + theme.m.card_gap, &plan.notes.join("\n"));
            }
            bottom = widgets::footnote(&mut canvas, theme, fonts, bottom,
                lang.among("确认已在外部保存数据备份。副系统以文件形式存放在主系统 Data 中，不改动分区表。",
                    "確認已在外部保存資料備份。副系統以檔案形式存放在主系統 Data 中，不改動分割表。",
                    "Confirm that you have an external backup. Secondary systems are stored as files on primary Data; the partition table is not changed."));
            if multi.package.as_ref().is_some_and(|package| cx.state.place_open(package.place)) {
                let (label, danger) = confirm_label(Confirm::MultiAndroidInstall, cx.state);
                let track = widgets::confirm(&mut canvas, theme, fonts, bottom + theme.m.card_gap, label, danger, cx.state.confirm);
                out.push(Hit { rect: track, action: Action::Confirm(Confirm::MultiAndroidInstall) });
                bottom = track.y + track.h;
            }
        }
        Some(Err(error)) => {
            let title = lang.among("安装预检失败", "安裝預檢失敗", "Installation preflight failed");
            let row = Row::new(title).icon(RED, Icon::Install).trail(Trail::None);
            bottom = widgets::list(&mut canvas, theme, fonts, bottom, &[row]).bottom;
            bottom = widgets::paragraph_card(&mut canvas, theme, fonts, bottom + theme.m.card_gap, error);
            bottom = widgets::footnote(&mut canvas, theme, fonts, bottom, lang.among(
                "预检只读，无需回收空间。", "預檢為唯讀，無須回收空間。", "The read-only check allocated no space.",
            ));
        }
        None if pending => {
            bottom = widgets::footnote(&mut canvas, theme, fonts, bottom, lang.among("正在检查容量", "正在檢查容量", "Checking capacity"));
        }
        None => {}
    }
    Frame::new(theme, fit(canvas, theme, bottom), out, multi_android_title(lang), top)
}

/// How installing from `source` is named: on the install page, and as the
/// title of the page that installs.
fn install_title(l: Lang, source: Source) -> &'static str {
    use texts::install::title;
    l.pick(match source {
        Source::Computer => title::FROM_COMPUTER,
        Source::File(Place::Storage) => title::FROM_STORAGE,
        Source::File(Place::UsbDrive) => title::FROM_USB_DRIVE,
        Source::Opened { .. } => title::FROM_FILES,
        Source::Asked { security: false } => title::SYSTEM_UPDATE,
        Source::Asked { security: true } => title::SECURITY_UPDATE,
        Source::Rescue => title::RESCUE,
    })
}

fn install_description(state: &State) -> &'static str {
    if state.raphael_layout == Some(false) {
        return state.lang.pick(crate::texts::ext::STATIC_LAYOUT_INSTALL_NOTE);
    }
    state.lang.pick(if state.raphael_retrofit {
        texts::install::WHAT_RAPHAEL_RETROFIT
    } else {
        crate::texts::ext::STATIC_LAYOUT_INSTALL_NOTE
    })
}

/// What a place is called at the top of its folders.
fn place_name(l: Lang, place: Place) -> &'static str {
    l.pick(match place {
        Place::Storage => texts::place::STORAGE,
        Place::UsbDrive => texts::place::USB_DRIVE,
    })
}

/// A one-line card on how things stand.
fn standing<'a>(title: &'a str, color: Rgba, icon: Icon, detail: &'a str) -> Row<'a> {
    Row::new(title).icon(color, icon).subtitle(detail).trail(Trail::None)
}

fn share(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64) as f32
    }
}

fn percent(share: f32) -> u32 {
    (share * 100.0).floor() as u32
}

/// What the card says while an install script runs, and how far it is: the
/// last line the script showed and how far it says it is, then Skyward
/// going back into the recovery partitions it wrote over.
fn script_stage<'a>(l: Lang, stage: Option<&Stage>, said: &'a [String]) -> (&'a str, Option<f32>) {
    let running = l.pick(texts::installing::RUNNING_SCRIPT);
    let last = said.iter().rev().map(|line| line.trim()).find(|line| !line.is_empty()).unwrap_or(running);
    match stage {
        Some(Stage::Script { thousandths }) => (last, Some(f32::from(*thousandths) / 1000.0)),
        _ => (last, None),
    }
}

/// What the install script showed, where there is any: its heading, and
/// under it the lines as the page's long list, the last thing on the page.
fn script_output(c: &mut Canvas, cx: &Ctx, y: f32, lines: &[String], rows: &mut Option<Rows>) -> f32 {
    if lines.is_empty() {
        return y;
    }
    let y = widgets::section(c, cx.t, cx.f, y, cx.state.lang.pick(texts::installing::SCRIPT_OUTPUT));
    *rows = Some(Rows { edges: widgets::output_edges(c, cx.t, cx.f, y, lines), action: None });
    y
}

/// Installing a package step by step: receiving what the computer sends
/// with `adb sideload`, or reading the file chosen, then installing it.
pub fn installing(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let (mut out, mut rows) = (Vec::new(), None);
    let top = t.m.content_top;
    let computer = s.source == Source::Computer;
    let bottom = match &s.install {
        Install::Idle | Install::Starting | Install::Ending if computer => {
            let row = standing(l.pick(texts::installing::SWITCHING_USB), GREEN, Icon::Usb, l.pick(texts::installing::TO_SIDELOAD));
            widgets::list(&mut c, t, f, top, &[row]).bottom
        }
        Install::Idle | Install::Starting | Install::Ending if s.source == Source::Rescue => {
            let row = standing(l.pick(texts::installing::SWITCHING_USB), GREEN, Icon::Usb, l.pick(texts::installing::TO_RESCUE));
            widgets::list(&mut c, t, f, top, &[row]).bottom
        }
        Install::Idle | Install::Starting | Install::Ending => {
            widgets::list(&mut c, t, f, top, &[Row::new(l.pick(texts::installing::READING_FILE)).icon(GREEN, Icon::Install).trail(Trail::None)]).bottom
        }
        Install::Opening => {
            let opening = Row::new(l.pick(texts::installing::OPENING_DATA)).icon(GREEN, Icon::Lock).trail(Trail::None);
            let y = widgets::list(&mut c, t, f, top, &[opening]).bottom;
            asked_package(&mut c, cx, y)
        }
        Install::Locked(_) => {
            let row = standing(l.pick(texts::installing::CANT_READ_YET), ORANGE, Icon::Lock, l.pick(texts::decrypt::NEEDED));
            let y = widgets::list(&mut c, t, f, top, &[row]).bottom;
            let open = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::page::DECRYPT))]);
            out.extend(hits(&open.rows, &[Action::Open(Screen::Decrypt)]));
            let y = widgets::footnote(&mut c, t, f, open.bottom, l.pick(texts::installing::INSTALLS_ONCE_DECRYPTED));
            asked_package(&mut c, cx, y)
        }
        Install::Waiting if s.source == Source::Rescue => {
            let row = standing(l.pick(texts::installing::WAITING), GREEN, Icon::Usb, l.pick(texts::installing::CONNECT));
            let y = widgets::list(&mut c, t, f, top, &[row]).bottom;
            let y = widgets::section(&mut c, t, f, y, l.pick(texts::installing::RUN_ON_COMPUTER));
            let y = widgets::info_card(&mut c, t, f, y, &[
                (l.pick(texts::installing::RESCUE_INSTALL), l.pick(texts::installing::RESCUE_INSTALL_NOTE).into()),
                ("adb rescue getprop", l.pick(texts::installing::RESCUE_GETPROP_NOTE).into()),
                ("adb rescue wipe userdata", l.pick(texts::installing::RESCUE_WIPE_NOTE).into()),
            ]);
            widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::RESCUE_NOTE))
        }
        Install::Waiting => {
            let row = standing(l.pick(texts::installing::WAITING), GREEN, Icon::Usb, l.pick(texts::installing::CONNECT));
            let y = widgets::list(&mut c, t, f, top, &[row]).bottom;
            let y = widgets::section(&mut c, t, f, y, l.pick(texts::installing::RUN_ON_COMPUTER));
            let y = widgets::info_card(&mut c, t, f, y, &[(l.pick(texts::installing::SIDELOAD), l.pick(texts::installing::SIDELOAD_FILE_NOTE).into())]);
            widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::SIDELOAD_NOTE))
        }
        Install::Checking { stage: Some(Stage::Signature { done, total }), .. } => {
            let read = share(*done, *total);
            let detail = texts::installing::read(l, percent(read));
            let y = widgets::progress_card(&mut c, t, f, top, l.pick(texts::installing::VERIFYING_SIGNATURE), &detail, Some(read));
            let note = l.pick(match s.source {
                Source::Computer => texts::installing::CANCEL_ENDS_SIDELOAD,
                Source::Rescue => texts::installing::CANCEL_LEAVES_RESCUE,
                Source::File(Place::Storage) | Source::Opened { drive: false } | Source::Asked { .. } => texts::installing::CANCEL,
                Source::File(Place::UsbDrive) | Source::Opened { drive: true } => texts::installing::CANCEL_KEEP_USB_DRIVE,
            });
            widgets::footnote(&mut c, t, f, y, note)
        }
        Install::Checking { size, .. } => {
            let detail = texts::installing::file_size(l, fmt::bytes(*size));
            let y = widgets::list(&mut c, t, f, top, &[standing(l.pick(texts::installing::READING_FILE), GREEN, Icon::Install, &detail)]).bottom;
            match s.source {
                Source::Computer | Source::Rescue => widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::KEEP_CABLE)),
                Source::File(Place::Storage) | Source::Opened { drive: false } | Source::Asked { .. } => y,
                Source::File(Place::UsbDrive) | Source::Opened { drive: true } => widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::KEEP_USB_DRIVE)),
            }
        }
        Install::Choosing(choice) => {
            let (name, holds) = fmt::image_kind(l, choice.kind);
            let detail = texts::installing::size_and_holds(l, fmt::bytes(choice.size), &holds);
            let y = widgets::list(&mut c, t, f, top, &[standing(name, GREEN, Icon::Install, &detail)]).bottom;
            let y = widgets::section(&mut c, t, f, y, l.pick(texts::flash::PARTITION));
            let rows: Vec<Row> = choice
                .partitions
                .iter()
                .enumerate()
                .map(|(k, p)| Row::new(&p.name).subtitle(fmt::partition_role(l, p)).trail(Trail::Check(Some(k) == choice.partition)))
                .collect();
            let parts = widgets::list(&mut c, t, f, y, &rows);
            let choose: Vec<Action> = (0..choice.partitions.len()).map(Action::FlashPartition).collect();
            out.extend(hits(&parts.rows, &choose));
            if choice.partition.is_none() {
                let note = l.pick(crate::texts::ext::CHOOSE_IMAGE_PART_NOTE);
                let bottom = widgets::footnote(&mut c, t, f, parts.bottom, note);
                return Frame::new(t, fit(c, t, bottom), out, install_title(l, s.source), top);
            };
            let (label, danger) = confirm_label(Confirm::Flash, cx.state);
            let track = widgets::confirm(&mut c, t, f, parts.bottom + t.m.dp(28.0), label, danger, s.confirm);
            out.push(Hit { rect: track, action: Action::Confirm(Confirm::Flash) });
            let note = l.pick(match s.source {
                Source::Computer => texts::flash::OVERWRITES_ENDS_SIDELOAD,
                Source::Rescue => texts::flash::OVERWRITES_LEAVES_RESCUE,
                Source::File(_) | Source::Opened { .. } | Source::Asked { .. } => texts::flash::OVERWRITES,
            });
            widgets::footnote(&mut c, t, f, track.y + track.h, note)
        }
        Install::Flashing { partition, stage } => {
            let (detail, done) = match stage {
                Some(Stage::Flashing { done, total }) => {
                    let s = share(*done, *total);
                    let detail = match done * 2 < *total {
                        true => texts::flash::writing(l, percent(s)),
                        false => texts::flash::verifying(l, percent(s)),
                    };
                    (detail, Some(s))
                }
                _ => (l.pick(texts::installing::GETTING_READY).into(), None),
            };
            let y = widgets::progress_card(&mut c, t, f, top, &texts::flash::flashing(l, partition), &detail, done);
            let keep = l.pick(match s.source {
                Source::Computer | Source::Rescue => texts::flash::KEEP_CABLE,
                Source::File(Place::Storage) | Source::Opened { drive: false } | Source::Asked { .. } => texts::flash::KEEP_POWER,
                Source::File(Place::UsbDrive) | Source::Opened { drive: true } => texts::flash::KEEP_USB_DRIVE,
            });
            widgets::footnote(&mut c, t, f, y, keep)
        }
        Install::ConfirmingScript { dynamic, cust_pool } => {
            let name = s.package_name.as_deref().unwrap_or(l.pick(texts::installing::FLASHABLE_ZIP));
            let detail = l.pick(texts::installing::SCRIPT_WARNING);
            let mut y = widgets::list(&mut c, t, f, top, &[standing(name, ORANGE, Icon::Install, detail)]).bottom;
            let responsibility = l.pick(crate::texts::ext::CONFIRM_ZIP_COMPAT_NOTE);
            y = widgets::footnote(&mut c, t, f, y, responsibility);
            if *dynamic {
                let note = l.pick(crate::texts::ext::DYNAMIC_ZIP_DETECTED);
                y = widgets::footnote(&mut c, t, f, y, note);
                if !s.raphael_retrofit {
                    let note = l.pick(crate::texts::ext::NOT_DYNAMIC_LAYOUT_NOTE);
                    y = widgets::footnote(&mut c, t, f, y, note);
                }
            }
            if *cust_pool {
                let note = l.pick(crate::texts::ext::ZIP_USES_CUST_POOL);
                y = widgets::footnote(&mut c, t, f, y, note);
            } else if *dynamic && s.raphael_retrofit {
                let note = l.pick(crate::texts::ext::LEAVE_THREE_POOL_NOTE);
                y = widgets::footnote(&mut c, t, f, y, note);
            }
            let (label, danger) = confirm_label(Confirm::RunScript, cx.state);
            let track = widgets::confirm(&mut c, t, f, y + t.m.dp(28.0), label, danger, s.confirm);
            out.push(Hit { rect: track, action: Action::Confirm(Confirm::RunScript) });
            let y = widgets::footnote(&mut c, t, f, track.y + track.h, l.pick(texts::installing::CANCEL_RUNS_NOTHING));
            let destination = s.install_log_destination().map_or_else(|| l.pick(texts::logs::TEMPORARY), |place| place_name(l, place));
            let export = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::logs::EXPORT)).subtitle(destination)]);
            out.extend(hits(&export.rows, &[Action::ExportLogs]));
            export.bottom
        }
        Install::Scripting { stage, .. } => {
            let (detail, done) = script_stage(l, stage.as_ref(), &s.script_output);
            let y = widgets::progress_card(&mut c, t, f, top, l.pick(texts::installing::SCRIPT), detail, done);
            let y = widgets::footnote(&mut c, t, f, y, until_installed(l, s.source));
            script_output(&mut c, cx, y, &s.script_output, &mut rows)
        }
        Install::Wiping => {
            let y = widgets::progress_card(&mut c, t, f, top, l.pick(texts::wipe::WIPING), factory_reset(s), None);
            widgets::footnote(&mut c, t, f, y, l.pick(texts::wipe::KEEP_POWER))
        }
        Install::Wiped(Ok(())) => {
            let made_anew = l.pick(texts::installing::DATA_MADE_ANEW);
            let note = if s.erase.data_reopenable { "" } else { made_anew };
            let y = widgets::list(&mut c, t, f, top, &[standing(l.pick(texts::wipe::WIPED), GREEN, Icon::Wipe, note)]).bottom;
            widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::MORE_COMMANDS))
        }
        Install::Wiped(Err(stop)) => {
            let (what, detail) = fmt::erase_stop(l, stop);
            let mut y = widgets::list(&mut c, t, f, top, &[standing(l.pick(texts::wipe::INCOMPLETE), RED, Icon::Wipe, &what)]).bottom;
            if let Some(d) = detail {
                y = widgets::footnote(&mut c, t, f, y, &d);
            }
            widgets::footnote(&mut c, t, f, y, l.pick(texts::installing::MORE_COMMANDS))
        }
        Install::PatchingBoot => widgets::progress_card(&mut c, t, f, top,
            l.pick(crate::texts::ext::PATCHING_BOOT_MAGISK), "", None),
        Install::Finished { outcome, damage } => {
            let y = finished(&mut c, cx, top, outcome, damage.as_ref(), &mut out, &mut rows);
            match &s.root.post_install_message {
                Some(message) => widgets::footnote(&mut c, t, f, y, message),
                None => y,
            }
        }
    };
    // What the system asked for says why, where it said.
    let bottom = match (s.source, &s.asked.reason) {
        (Source::Asked { .. }, Some(reason)) => widgets::info_card(&mut c, t, f, bottom + t.m.dp(12.0), &[(l.pick(texts::installing::REASON), reason.clone())]),
        _ => bottom,
    };
    Frame { rows, ..Frame::new(t, fit(c, t, bottom), out, install_title(l, s.source), top) }
}

/// The package the system asked for, by the path it gave, at `y`.
fn asked_package(c: &mut Canvas, cx: &Ctx, y: f32) -> f32 {
    let name = cx.state.package_name.clone().unwrap_or_default();
    widgets::info_card(c, cx.t, cx.f, y + cx.t.m.dp(12.0), &[(cx.state.lang.pick(texts::installing::PACKAGE), name)])
}

fn post_install_wipe(c: &mut Canvas, cx: &Ctx, top: f32, out: &mut Vec<Hit>) -> f32 {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let y = widgets::section(c, t, f, top, l.pick(crate::texts::ext::POST_INSTALL_WIPE));
    let [data, cache] = s.post_install_wipe;
    let mut rows = vec![Row::new(l.pick(crate::texts::ext::WIPE_DATA))
        .subtitle(l.pick(crate::texts::ext::WIPE_DATA_SUB))
        .trail(Trail::Check(data))];
    let mut actions = vec![Action::PostInstallData];
    if s.cache_partition {
        rows.push(Row::new(l.pick(crate::texts::ext::WIPE_CACHE)).trail(Trail::Check(cache)));
        actions.push(Action::PostInstallCache);
    }
    let list = widgets::list(c, t, f, y, &rows);
    out.extend(hits(&list.rows, &actions));
    if !(data || cache && s.cache_partition) { return list.bottom; }
    let (label, danger) = confirm_label(Confirm::PostInstallWipe, s);
    let track = widgets::confirm(c, t, f, list.bottom + t.m.dp(16.0), label, danger, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::PostInstallWipe) });
    track.y + track.h
}

/// What not to do while a package from `source` is installed.
fn until_installed(l: Lang, source: Source) -> &'static str {
    l.pick(match source {
        Source::Computer | Source::Rescue => texts::installing::UNTIL_KEEP_CABLE,
        Source::File(Place::Storage) | Source::Opened { drive: false } | Source::Asked { .. } => texts::installing::UNTIL_KEEP_POWER,
        Source::File(Place::UsbDrive) | Source::Opened { drive: true } => texts::installing::UNTIL_KEEP_USB_DRIVE,
    })
}

/// How an install ended, and where to go from there: another package from
/// the computer, or back to choose another file.
fn finished(
    c: &mut Canvas,
    cx: &Ctx,
    top: f32,
    outcome: &Outcome,
    damage: Option<&Damage>,
    out: &mut Vec<Hit>,
    rows: &mut Option<Rows>,
) -> f32 {
    let (t, f, source, l) = (cx.t, cx.f, cx.state.source, cx.state.lang);
    let gap = t.m.card_gap;
    use texts::installed;
    let choose_another = installed::CHOOSE_ANOTHER;
    let (again, another) = match source {
        Source::Computer => (Row::new(l.pick(installed::SEND_AGAIN)).icon(GREEN, Icon::Usb), Action::Sideload),
        Source::File(_) | Source::Opened { .. } => (Row::new(l.pick(choose_another)).icon(GREEN, Icon::Folder), Action::Back),
        Source::Asked { .. } => (Row::new(l.pick(choose_another)).icon(GREEN, Icon::Folder), Action::Open(Screen::Install)),
        Source::Rescue => (Row::new(l.pick(installed::LEAVE_RESCUE)).icon(GREEN, Icon::Usb), Action::Back),
    };
    let restart = Row::new(l.pick(installed::REBOOT_TO_SYSTEM)).icon(ORANGE, Icon::Power);
    let done = l.pick(installed::INSTALLED);
    let nothing_written = l.pick(installed::NOTHING_WRITTEN);
    match outcome {
        Outcome::Flashed { partition } => {
            let detail = installed::flashed_whole(l, partition);
            let y = widgets::list(c, t, f, top, &[standing(l.pick(installed::FLASHED), GREEN, Icon::Install, &detail)]).bottom;
            let mut rows = vec![restart];
            let mut acts = vec![Action::RebootTo(Target::System)];
            if *partition == "recovery" {
                rows.push(Row::new(l.pick(installed::REBOOT_TO_RECOVERY)).icon(ORANGE, Icon::Power));
                acts.push(Action::RebootTo(Target::Recovery));
            }
            rows.push(again);
            acts.push(another);
            let next = widgets::list(c, t, f, y + gap, &rows);
            out.extend(hits(&next.rows, &acts));
            afterwards_of(c, cx, next.bottom, true)
        }
        Outcome::Ran { .. } => {
            let ran = l.pick(installed::SCRIPT_RAN);
            let y = widgets::list(c, t, f, top, &[standing(done, GREEN, Icon::Install, ran)]).bottom;
            let next = widgets::list(c, t, f, y + gap, &[restart, again]);
            out.extend(hits(&next.rows, &[Action::RebootTo(Target::System), another]));
            let y = if cx.state.offers_post_install_wipe() { post_install_wipe(c, cx, next.bottom, out) } else { next.bottom };
            let y = afterwards_of(c, cx, y, true);
            script_output(c, cx, y, &cx.state.script_output, rows)
        }
        Outcome::Cancelled => {
            let y = widgets::list(c, t, f, top, &[standing(l.pick(installed::CANCELLED), SLATE, Icon::Install, nothing_written)]).bottom;
            let next = widgets::list(c, t, f, y + gap, &[again]);
            out.extend(hits(&next.rows, &[another]));
            next.bottom
        }
        Outcome::Refused(r) => {
            let reason = fmt::refusal(l, r, &cx.info.codename, source, cx.state.zone());
            let y = widgets::list(c, t, f, top, &[standing(l.pick(installed::CANT_INSTALL), ORANGE, Icon::Install, &reason)]).bottom;
            // What the system asked for and did not go in leaves the phone
            // where it was, from which it may go back to the system.
            let (rows, acts) = match source {
                Source::Asked { .. } => (vec![again, restart], vec![another, Action::RebootTo(Target::System)]),
                _ => (vec![again], vec![another]),
            };
            let next = widgets::list(c, t, f, y + gap, &rows);
            out.extend(hits(&next.rows, &acts));
            let y = widgets::footnote(c, t, f, next.bottom, nothing_written);
            afterwards_of(c, cx, y, false)
        }
        Outcome::Failed(failure) => {
            let (what, detail) = fmt::failure(l, failure, source);
            let y = widgets::list(c, t, f, top, &[standing(l.pick(installed::FAILED), RED, Icon::Install, &what)]).bottom;
            let next = widgets::list(c, t, f, y + gap, &[again, restart]);
            out.extend(hits(&next.rows, &[another, Action::RebootTo(Target::System)]));
            // The package is sent again, or installed or flashed again.
            let sent = matches!(source, Source::Computer | Source::Rescue);
            let warning = match (damage, sent) {
                (Some(Damage::Partition(p)), true) => installed::damage::partition_send(l, p),
                (Some(Damage::Partition(p)), false) => installed::damage::partition_flash(l, p),
                (Some(Damage::Script), true) => l.pick(installed::damage::SCRIPT_SEND).into(),
                (Some(Damage::Script), false) => l.pick(installed::damage::SCRIPT_INSTALL).into(),
                (None, _) => l.pick(installed::damage::NONE).to_string(),
            };
            let mut y = widgets::footnote(c, t, f, next.bottom, &warning);
            if let Some(d) = detail {
                y = widgets::footnote(c, t, f, y, &d);
            }
            let y = afterwards_of(c, cx, y, false);
            script_output(c, cx, y, &cx.state.script_output, rows)
        }
    }
}

/// What comes after an install, where it is not the user's to choose:
/// rescue waits for the computer's next command, and a package the system
/// asked for, once in, has the phone leave on its own.
fn afterwards_of(c: &mut Canvas, cx: &Ctx, y: f32, installed: bool) -> f32 {
    let l = cx.state.lang;
    let leaving = match cx.state.asked.shutdown_after {
        true => texts::installed::leaving::POWER_OFF,
        false => texts::installed::leaving::REBOOT,
    };
    match cx.state.source {
        Source::Rescue => widgets::footnote(c, cx.t, cx.f, y, l.pick(texts::installing::MORE_COMMANDS)),
        Source::Asked { .. } if installed => widgets::footnote(c, cx.t, cx.f, y, l.pick(leaving)),
        _ => y,
    }
}

/// What a factory reset erases, as the wipe page tells it of its first
/// choice, and the page that carries one out for the system tells it.
fn factory_reset(s: &State) -> &'static str {
    s.lang.pick(match s.cache_partition {
        true => texts::wipe::factory_reset::WITH_CACHE,
        false => texts::wipe::factory_reset::WITHOUT_CACHE,
    })
}

/// A choice of the wipe page as it lists it: its title, and exactly what it
/// erases.
fn wipe_row(w: Wipe, s: &State) -> (&'static str, String) {
    use texts::wipe::{part, what};
    let l = s.lang;
    let (title, what): (Text, String) = match w {
        Wipe::All => return (
            l.among("格式化 Data", "格式化 Data", "Format Data"),
            l.among("清空应用、设置和内部存储，并重建所需的加密元数据。",
                "清空應用程式、設定和內部儲存空間，並重建所需的加密中繼資料。",
                "Erases apps, settings and internal storage, and resets encryption metadata as required.").into(),
        ),
        Wipe::AppData => (part::APP_DATA, l.pick(what::APP_DATA).into()),
        Wipe::Media => (part::MEDIA, l.pick(what::MEDIA).into()),
        Wipe::AppCaches => (part::APP_CACHES, l.pick(what::APP_CACHES).into()),
        Wipe::SystemCaches => (part::SYSTEM_CACHES, l.pick(what::SYSTEM_CACHES).into()),
        Wipe::Art => return ("Dalvik / ART", l.pick(what::ART).into()),
        Wipe::Logs => match s.phone_logs {
            0 => (part::LOGS, l.pick(what::LOGS).into()),
            n => (part::LOGS, what::logs_and_own(l, n as u64)),
        },
        Wipe::Updates => (part::UPDATES, l.pick(what::UPDATES).into()),
        Wipe::Cache => (part::CACHE, l.pick(what::CACHE).into()),
    };
    (l.pick(title), what)
}

pub fn wipe(cx: &Ctx, screen: Screen) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let other = screen == Screen::OtherWipe;
    let other_title = crate::app::other_wipe_title(l);
    let items: Vec<_> = s.wipe_choices(screen).collect();
    let labels: Vec<_> = items.iter().map(|&item| wipe_row(item, s)).collect();
    let rows: Vec<_> = items.iter().zip(&labels).map(|(&item, (name, description))| {
        Row::new(name).subtitle(description).trail(Trail::Check(s.wipe_selected(item)))
    }).collect();
    let choices = widgets::list(&mut c, t, f, top, &rows);
    out.extend(hits(&choices.rows, &items.iter().copied().map(Action::WipeItem).collect::<Vec<_>>()));
    let label = if s.wipe_selected(Wipe::All) && !other {
        l.among("滑动格式化 Data", "滑動格式化 Data", "Swipe to format Data")
    } else { confirm_label(Confirm::Wipe, s).0 };
    let bottom = if s.wipe_selected(Wipe::AppData) && !other || s.wipe_selected(Wipe::AppCaches) && other {
        widgets::footnote(&mut c, t, f, choices.bottom, l.pick(texts::wipe::NOTE))
    } else {
        choices.bottom
    };
    let track = widgets::confirm(&mut c, t, f, bottom + t.m.card_gap, label, true, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::Wipe) });
    let mut bottom = track.y + track.h;
    if !other {
        let link = widgets::list(&mut c, t, f, bottom + t.m.card_gap, &[Row::new(other_title)]);
        out.extend(hits(&link.rows, &[Action::Open(Screen::OtherWipe)]));
        bottom = link.bottom;
    } else if let Some(result) = &s.filesystems {
        match result {
            Ok(partitions) => {
                let targets: Vec<_> = partitions.iter().enumerate().filter(|(_, row)| row.can_wipe()).collect();
                if !targets.is_empty() {
                    let title = l.among("格式化分区", "格式化分割區", "Format partitions");
                    let y = widgets::section(&mut c, t, f, bottom, title);
                    let details: Vec<_> = targets.iter().map(|(_, row)| {
                        format!("{} · {}", fs_held(l, row, &s.data), fmt::bytes(row.size))
                    }).collect();
                    let rows: Vec<_> = targets.iter().zip(&details)
                        .map(|((_, row), detail)| Row::new(&row.name).subtitle(detail))
                        .collect();
                    let list = widgets::list(&mut c, t, f, y, &rows);
                    out.extend(hits(&list.rows, &targets.iter().map(|(index, _)| Action::OpenFilesystem(*index)).collect::<Vec<_>>()));
                    bottom = list.bottom;
                }
            }
            Err(error) => bottom = widgets::footnote(&mut c, t, f, bottom, error),
        }
    }
    Frame::new(t, fit(c, t, bottom), out, if other { other_title } else { l.pick(texts::page::WIPE) }, top)
}

/// A page laid out above the on-screen keyboard: where the keyboard's top
/// is, and its keys as touch targets.
fn keyboard_hits(c: &mut Canvas, t: &Theme, f: &Fonts, s: &State, enter: &str, out: &mut Vec<Hit>) -> f32 {
    let top = t.m.h as f32 - widgets::keyboard_height(t);
    let keys = widgets::keyboard(c, t, f, s.lang, top, s.layer, s.key_held(), enter);
    out.extend(keys.into_iter().map(|(rect, cap)| Hit { rect, action: Action::Type(cap) }));
    top
}

/// Finding a feature or partition: the field where the title would be, the
/// button that leaves the search beside it, what it finds, and the
/// keyboard.
pub fn search(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let m = &t.m;
    let mut c = page(cx);
    let mut out = Vec::new();
    let (at, cancel) = widgets::search_layout(t);
    let field = widgets::search_field(&mut c, t, f, at.x, at.w, at.y + at.h / 2.0, &s.search, l.pick(texts::search::HINT));
    widgets::cancel_button(&mut c, t, cancel);
    out.push(Hit { rect: cancel, action: Action::CloseSearch });
    let top = field.field.y + field.field.h + m.dp(12.0);
    let kb_top = m.h as f32 - widgets::keyboard_height(t);
    if s.search.trim().is_empty() {
        widgets::footnote(&mut c, t, f, top, l.pick(texts::search::HOW));
    } else {
        let found = search::find_on(&s.search, l, |screen| s.offers(screen));
        if found.is_empty() {
            let none = texts::search::none(l, s.search.trim());
            widgets::list(&mut c, t, f, top, &[Row::new(&none).trail(Trail::None)]);
        } else {
            let rows: Vec<Row> = found.iter().map(|e| Row::new(l.pick(e.title)).subtitle(l.pick(e.place))).collect();
            let list = widgets::list(&mut c, t, f, top, &rows);
            // The keyboard covers what does not fit above it.
            let shown = list.rows.iter().zip(&found).filter(|(r, _)| r.y + r.h <= kb_top);
            out.extend(shown.map(|(&rect, e)| Hit { rect, action: e.action() }));
        }
    }
    let find = l.pick(texts::search::SEARCH);
    keyboard_hits(&mut c, t, f, s, find, &mut out);
    if let Some(rect) = field.clear {
        out.push(Hit { rect, action: Action::ClearSearch });
    }
    Frame { back: false, header: false, caret: Some(field.caret), edit_lines: vec![(LineTarget::Search, field.touch)],
        ..Frame::new(t, c, out, find, 0.0) }
}

/// Backing up: what to take, where it goes, and how.
pub fn backup(cx: &Ctx) -> Frame {
    let (t, f, s, i, l) = (cx.t, cx.f, cx.state, cx.info, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::backup::CONTENTS));
    let system = if !s.system_backup_available {
        l.pick(crate::texts::ext::BACKUP_SYS_AFTER_ROM)
    } else if s.raphael_retrofit { l.pick(crate::texts::ext::SUPER_BACKING_DEVS) }
    else { "system, vendor" };
    let (data, media) = match s.data == Data::Open {
        true => (texts::backup::DATA_HOLDS, texts::backup::MEDIA_HOLDS),
        false => (texts::backup::DATA_HOLDS_LOCKED, texts::backup::MEDIA_HOLDS_LOCKED),
    };
    let boot = if s.stock_backup { "boot, recovery, dtbo, vbmeta" } else { l.pick(texts::backup::BOOT_HOLDS) };
    let modem = l.pick(texts::backup::MODEM_HOLDS);
    let media = if s.raphael_staging {
        l.pick(crate::texts::ext::SHARED_STORAGE_UNINIT)
    } else { l.pick(media) };
    let subs = [boot, system, l.pick(data), media, modem];
    let shown: &[usize] = if s.stock_backup && s.data != Data::Open { &[0, 1, 4] } else { &[0, 1, 2, 3, 4] };
    let rows: Vec<Row> = shown.iter().map(|&k| Row::new(l.pick(BACKUP_PARTS[k])).subtitle(subs[k]).trail(Trail::Check(s.backup[k]))).collect();
    let parts = widgets::list(&mut c, t, f, y, &rows);
    out.extend(parts.rows.iter().zip(shown).filter(|&(_, &part)| part != SYSTEM_PART || s.system_backup_available)
        .filter(|&(_, &part)| part != MEDIA_PART || !s.raphael_staging)
        .map(|(&rect, &part)| Hit { rect, action: Action::BackupPart(part) }));
    let mut bottom = parts.bottom;
    if !s.backup_images.is_empty() {
        let count = s.backup_images.iter().filter(|(name, _, _)| s.backup_images_selected.contains(name)).count();
        let summary = format!("{} {}", l.pick(crate::texts::ext::SELECTED_PREFIX), count);
        let images = widgets::list(&mut c, t, f, bottom + t.m.dp(12.0), &[Row::new(backup_images_title(l)).subtitle(&summary).trail(Trail::Arrow)]);
        out.push(Hit { rect: images.rows[0], action: Action::Open(Screen::BackupImages) });
        bottom = images.bottom;
    }
    let y = widgets::section(&mut c, t, f, bottom, l.pick(texts::backup::SAVE_TO));
    let storage = match (s.data.storage_open(), i.storage.free.map(fmt::gb)) {
        (true, Some(free)) => texts::backup::free(l, free),
        (true, None) => l.pick(texts::backup::FREE_UNKNOWN).to_string(),
        (false, _) if s.data == Data::Erased => l.pick(texts::data::ERASED).to_string(),
        (false, _) => l.pick(texts::decrypt::NEEDED).to_string(),
    };
    let usb = l.pick(match &s.usb_drive {
        Some(UsbDrive::Shown) => texts::backup::CONNECTED,
        Some(UsbDrive::Unreadable(_)) => texts::usb_drive::UNREADABLE,
        None => texts::usb_drive::WANTED,
    });
    let usb_row = Row::new(place_name(l, Place::UsbDrive)).subtitle(usb).trail(Trail::Check(s.backup_to == Place::UsbDrive));
    let places = if s.stock_backup && !s.only_a_internal_backup {
        widgets::list(&mut c, t, f, y, &[usb_row])
    } else {
        let storage_row = Row::new(place_name(l, Place::Storage)).subtitle(&storage).trail(Trail::Check(s.backup_to == Place::Storage));
        let places = widgets::list(&mut c, t, f, y, &[storage_row, usb_row]);
        out.extend(hits(&places.rows, &[Action::BackupTo(Place::Storage), Action::BackupTo(Place::UsbDrive)]));
        places
    };
    let y = widgets::section(&mut c, t, f, places.bottom, l.pick(texts::common::OPTIONS));
    let options = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::backup::COMPRESS)).subtitle(l.pick(texts::backup::COMPRESS_NOTE)).trail(Trail::Switch(s.compress)),
        Row::new(l.pick(texts::backup::VERIFY)).subtitle(l.pick(texts::backup::VERIFY_NOTE)).trail(Trail::Switch(s.verify)),
        Row::new(l.pick(crate::texts::ext::PWD_ENCRYPTION))
            .subtitle(l.pick(crate::texts::ext::PWD_FORGOT_WARNING))
            .trail(Trail::Switch(s.encrypt_backup)),
        Row::new(l.pick(texts::backup::IMAGE_DIRECT))
            .subtitle(l.pick(texts::backup::IMAGE_DIRECT_NOTE))
            .trail(Trail::Switch(s.image_direct)),
    ]);
    out.push(Hit { rect: options.rows[0], action: Action::Toggle(Switch::Compress) });
    out.push(Hit { rect: options.rows[1], action: Action::Toggle(Switch::Verify) });
    out.push(Hit { rect: options.rows[2], action: Action::ToggleBackupEncryption });
    out.push(Hit { rect: options.rows[3], action: Action::Toggle(Switch::ImageDirect) });
    let mut y = widgets::footnote(&mut c, t, f, options.bottom, l.pick(texts::backup::NOTE));
    if s.only_a_internal_backup {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::BACKUP_INTERNAL_WIPE_NOTE));
    } else if s.stock_backup {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::BACKUP_OTG_UNLOCK_NOTE));
    }
    let (label, danger) = confirm_label(Confirm::Backup, cx.state);
    let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::Backup) });
    Frame::new(t, fit(c, t, track.y + track.h), out, l.pick(texts::page::BACKUP), top)
}

fn backup_images_title(l: crate::lang::Lang) -> &'static str {
    l.pick(crate::texts::ext::CUSTOM_PART_IMAGES)
}

fn backup_images(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let top = t.m.content_top;
    let mut c = long_page(cx);
    let labels: Vec<_> = s.backup_images.iter().map(|(_, size, logical)| format!("{} · {}",
        if *logical { l.pick(crate::texts::ext::LOGICAL_PART) } else { l.pick(crate::texts::ext::PHYSICAL_PART) }, fmt::bytes(*size))).collect();
    let rows: Vec<_> = s.backup_images.iter().zip(&labels).map(|((name, _, _), label)|
        Row::new(name).subtitle(label).trail(Trail::Check(s.backup_images_selected.contains(name)))).collect();
    let list = widgets::list(&mut c, t, f, top, &rows);
    let hits = list.rows.iter().enumerate().map(|(index, &rect)| Hit { rect, action: Action::BackupImage(index) }).collect();
    Frame::new(t, fit(c, t, list.bottom), hits, backup_images_title(l), top)
}

fn backup_password(cx: &Ctx, saving: bool) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let title = if saving && s.backup_password_first.is_some() {
        l.pick(crate::texts::ext::CONFIRM_BACKUP_PWD)
    } else if saving {
        l.pick(crate::texts::ext::SET_BACKUP_PWD)
    } else {
        l.pick(crate::texts::ext::ENTER_BACKUP_PWD)
    };
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let label = if saving { l.pick(crate::texts::ext::MIN_8_CHARS) }
        else { l.pick(crate::texts::ext::BACKUP_PWD_NOT_LOCK) };
    let y = widgets::section_first(&mut c, t, f, top, label);
    let masked = "•".repeat(s.backup_password.as_str().chars().count());
    let (_, caret) = widgets::text_field(&mut c, t, f, y, &masked);
    keyboard_hits(&mut c, t, f, s, l.pick(crate::texts::ext::CONTINUE_BTN), &mut out);
    Frame { caret: Some(caret), ..Frame::new(t, c, out, title, top) }
}

/// The backups found, newest first, to restore one; those that cannot be
/// read are listed after them, to be deleted.
pub fn restore(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::restore::BACKUPS));
    let bottom = if s.backups.is_empty() {
        widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::restore::NONE)).trail(Trail::None)]).bottom
    } else {
        let lines: Vec<(String, String)> = s
            .backups
            .iter()
            .map(|b| match &b.held {
                Ok(h) => (fmt::datetime(l, h.made, s.zone()), format!("{} · {} · {}", fmt::parts(l, &h.parts), fmt::bytes(h.size), place_name(l, b.place))),
                Err(_) => (b.name.clone(), format!("{} · {}", l.pick(texts::common::UNREADABLE), place_name(l, b.place))),
            })
            .collect();
        let rows: Vec<Row> = lines.iter().map(|(title, sub)| Row::new(title).subtitle(sub)).collect();
        let list = widgets::list(&mut c, t, f, y, &rows);
        out.extend(list.rows.iter().enumerate().map(|(k, &rect)| Hit { rect, action: Action::OpenBackup(k) }));
        list.bottom
    };
    let bottom = widgets::footnote(&mut c, t, f, bottom, l.pick(texts::restore::NOTE));
    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::page::RESTORE), top)
}

/// One backup: when and where it was made, and which of its parts to
/// restore. One made on another phone is not restored here, and one that
/// cannot be read can only be deleted.
pub fn restore_backup(cx: &Ctx) -> Frame {
    let (t, f, s, i, l) = (cx.t, cx.f, cx.state, cx.info, cx.state.lang);
    let (entry, chosen) = s.restore.as_ref().expect("the restore page shows a backup");
    let extra_rows = entry.held.as_ref().map_or(0, |h| h.images.len());
    let mut c = sheet(cx, (t.m.h * 3).max(t.m.h + (extra_rows as f32 * t.m.dp(104.0)).ceil() as u32), t.pal.bg);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let location = l.pick(texts::common::LOCATION);
    let y = match &entry.held {
        Err(why) => {
            let facts = [(l.pick(texts::restore::FOLDER), entry.name.clone()), (location, place_name(l, entry.place).to_string())];
            let y = widgets::info_card(&mut c, t, f, top, &facts);
            widgets::footnote(&mut c, t, f, y, &texts::restore::unreadable(l, why))
        }
        Ok(held) => {
            let mut facts = vec![
                (l.pick(texts::restore::MADE), fmt::datetime(l, held.made, s.zone())),
                (l.pick(texts::common::SIZE), fmt::bytes(held.size)),
                (location, place_name(l, entry.place).to_string()),
            ];
            if let Some(system) = &held.system {
                facts.push((l.pick(texts::restore::SYSTEM_VERSION), system.clone()));
            }
            if let Some(dynamic) = held.raphael_layout {
                facts.push((l.pick(crate::texts::ext::PARTITION_LAYOUT), if dynamic {
                    l.pick(crate::texts::ext::DYNAMIC_LAYOUT)
                } else { l.pick(crate::texts::ext::STATIC_LAYOUT) }.into()));
            }
            if held.encrypted {
                facts.push((l.pick(crate::texts::ext::ENCRYPTION), l.pick(crate::texts::ext::BACKUP_PWD_REQUIRED).into()));
            }
            let y = widgets::info_card(&mut c, t, f, top, &facts);
            let images = entry.restorable_images(s);
            {
                let same_device = held.device == i.codename;
                let allowed = if same_device { entry.restorable_parts(s) } else { [false; 5] };
                let y = if same_device { y } else {
                    widgets::footnote(&mut c, t, f, y, &texts::backup::refused::other_phone(l, &held.device))
                };
                let kept: Vec<usize> = (0..BACKUP_PARTS.len()).filter(|&k| held.parts[k]).collect();
                let members = held.contents.each_ref().map(|names| names.join(", "));
                let unavailable = l.pick(crate::texts::ext::NOT_RESTORABLE);
                let rows: Vec<Row> = kept.iter().map(|&k| {
                    let row = Row::new(l.pick(BACKUP_PARTS[k]));
                    let row = if members[k].is_empty() { row } else { row.subtitle(&members[k]) };
                    if allowed[k] { row.trail(Trail::Check(chosen[k])) } else { row.tag(unavailable).trail(Trail::None) }
                }).collect();
                let mut bottom = y;
                if !rows.is_empty() {
                    let sec = widgets::section(&mut c, t, f, bottom, l.pick(texts::restore::CONTENTS));
                    let list = widgets::list(&mut c, t, f, sec, &rows);
                    out.extend(list.rows.iter().zip(&kept).filter(|&(_, &k)| allowed[k])
                        .map(|(&rect, &k)| Hit { rect, action: Action::RestorePart(k) }));
                    bottom = list.bottom;
                }
                if !held.images.is_empty() {
                    let sec = widgets::section(&mut c, t, f, bottom, l.pick(crate::texts::ext::SINGLE_PART_IMAGES));
                    let rows: Vec<Row> = held.images.iter().map(|name| {
                        let row = Row::new(name);
                        if same_device && images.contains(&name.as_str()) { row.trail(Trail::Check(s.restore_images.contains(name))) }
                        else { row.tag(unavailable).trail(Trail::None) }
                    }).collect();
                    let list = widgets::list(&mut c, t, f, sec, &rows);
                    if same_device {
                        out.extend(list.rows.iter().zip(&held.images).filter_map(|(&rect, name)| {
                            images.iter().position(|&available| available == name).map(|index| Hit { rect, action: Action::RestoreImage(index) })
                        }));
                    }
                    bottom = list.bottom;
                }
                if same_device && (kept.iter().any(|&k| !allowed[k]) || images.len() < held.images.len()) {
                    bottom = widgets::footnote(&mut c, t, f, bottom, l.pick(crate::texts::ext::UNRESTORABLE_NOTE));
                }
                if same_device && allowed[EFS_PART] {
                    bottom = widgets::footnote(&mut c, t, f, bottom, l.pick(crate::texts::ext::EFS_RESTORE_WARNING));
                }
                if same_device && (allowed.contains(&true) || !images.is_empty()) {
                    let mut y = widgets::footnote(&mut c, t, f, bottom, l.pick(texts::restore::OVERWRITES));
                    if chosen[DATA_PART] {
                        y = widgets::footnote(&mut c, t, f, y, l.pick(texts::restore::DATA_NOTE));
                    }
                    if chosen[MEDIA_PART] {
                        y = widgets::footnote(&mut c, t, f, y, l.pick(texts::restore::MEDIA_NOTE));
                    }
                    // A different vbmeta and system pair may no longer boot.
                    if let (Some(was), Some(now)) = (&held.system, &i.os_version)
                        && was != now
                        && chosen[0] != chosen[1]
                    {
                        y = widgets::footnote(&mut c, t, f, y, &texts::restore::other_version(l, was, now));
                    }
                    let (label, danger) = confirm_label(Confirm::Restore, cx.state);
                    let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
                    out.push(Hit { rect: track, action: Action::Confirm(Confirm::Restore) });
                    track.y + track.h
                } else { bottom }
            }
        }
    };
    let delete = widgets::list(&mut c, t, f, y + t.m.dp(28.0), &[Row::new(l.pick(texts::restore::DELETE)).tint(t.pal.danger).trail(Trail::None)]);
    out.extend(hits(&delete.rows, &[Action::AskDelete]));
    let mut bottom = delete.bottom;
    if s.asking_delete {
        let y = widgets::footnote(&mut c, t, f, delete.bottom, l.pick(texts::restore::ASK_DELETE));
        let (label, danger) = confirm_label(Confirm::DeleteBackup, cx.state);
        let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::DeleteBackup) });
        bottom = track.y + track.h;
    }
    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::restore::TITLE), top)
}

/// The share of its pass the part under way has done.
fn part_share(a: &BackupAt) -> f32 {
    if a.of == 0 {
        1.0
    } else {
        share(a.done, a.of).min(1.0)
    }
}

/// How far backing up or restoring has come over all, 0 to 1, and the
/// bytes of the parts the pass under way has gone through, the part under
/// way by its share. Each part counts by its bytes in each pass: a restore
/// checks all its parts first, and a backup checks them last.
fn job_progress(job: &BackupJob, a: &BackupAt) -> (f32, u64) {
    let total: u64 = job.plan.iter().map(|(_, n)| n).sum();
    let before: u64 = job.plan[..a.item].iter().map(|(_, n)| n).sum();
    let passed = before as f64 + f64::from(part_share(a)) * job.plan[a.item].1 as f64;
    let second = job.checks && a.checking != job.restore;
    let passes = if job.checks { 2.0 } else { 1.0 };
    let over = (if second { total as f64 } else { 0.0 } + passed) / (passes * total.max(1) as f64);
    (over as f32, passed as u64)
}

/// What a backup or a restore does to a part as it goes through them:
/// takes it, puts it back, or checks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    BackUp,
    Restore,
    Verify,
}

impl Pass {
    /// The pass that writes: a restore's, or a backup's.
    fn writing(restore: bool) -> Pass {
        if restore { Pass::Restore } else { Pass::BackUp }
    }

    /// The pass a job is on at `a`.
    fn at(job: &BackupJob, a: &BackupAt) -> Pass {
        if a.checking { Pass::Verify } else { Pass::writing(job.restore) }
    }

    /// Under way: 正在备份, Backing up.
    fn doing(self) -> Text {
        match self {
            Pass::BackUp => texts::backup::job::BACKING_UP,
            Pass::Restore => texts::backup::job::RESTORING,
            Pass::Verify => texts::backup::job::VERIFYING,
        }
    }

    /// Done to a part: 已备份, Backed up.
    fn done(self) -> Text {
        match self {
            Pass::BackUp => texts::backup::job::BACKED_UP,
            Pass::Restore => texts::backup::job::RESTORED,
            Pass::Verify => texts::backup::job::VERIFIED,
        }
    }

    /// Under way on the part `name`: 正在备份 boot.
    fn doing_part(self, l: Lang, name: &str) -> String {
        match self {
            Pass::BackUp => texts::backup::job::backing_up_part(l, name),
            Pass::Restore => texts::backup::job::restoring_part(l, name),
            Pass::Verify => texts::backup::job::verifying_part(l, name),
        }
    }

    /// Under way on a part, `p` hundredths of it done: 正在备份 37%.
    fn doing_share(self, l: Lang, p: u32) -> String {
        match self {
            Pass::BackUp => texts::backup::job::backing_up_share(l, p),
            Pass::Restore => texts::backup::job::restoring_share(l, p),
            Pass::Verify => texts::backup::job::verifying_share(l, p),
        }
    }

    /// How much of the whole is done: 已备份 1.2GB，共 5.0GB.
    fn done_of(self, l: Lang, passed: &str, total: &str) -> String {
        match self {
            Pass::BackUp => texts::backup::job::backed_up_of(l, passed, total),
            Pass::Restore => texts::backup::job::restored_of(l, passed, total),
            Pass::Verify => texts::backup::job::verified_of(l, passed, total),
        }
    }
}

/// Where part `k` of a backup or restore stands, as its row says it.
fn part_state(l: Lang, job: &BackupJob, k: usize) -> String {
    use std::cmp::Ordering;
    use texts::backup::job as said;
    let wrote = Pass::writing(job.restore).done();
    let ended = job.outcome.is_some();
    let a = match (&job.outcome, job.at) {
        (Some(BackupEnd::Saved(_)), _) => return l.pick(if job.checks { said::VERIFIED } else { wrote }).to_string(),
        (Some(BackupEnd::Restored { .. }), _) => return l.pick(wrote).to_string(),
        (_, None) => return l.pick(if ended { said::NOT_STARTED } else { texts::common::WAITING }).to_string(),
        (_, Some(a)) => a,
    };
    let state = match k.cmp(&a.item) {
        Ordering::Less if a.checking => said::VERIFIED,
        Ordering::Less => wrote,
        Ordering::Equal if ended => texts::common::UNFINISHED,
        Ordering::Equal => return Pass::at(job, &a).doing_share(l, percent(part_share(&a))),
        // Ahead of the pass under way: a backup checks its parts once all
        // are written, and a restore writes them once all are checked.
        Ordering::Greater => match (a.checking, job.restore, ended) {
            (true, false, false) => wrote,
            (true, false, true) => said::NOT_VERIFIED,
            (false, false, false) | (true, true, false) => texts::common::WAITING,
            (false, false, true) => said::NOT_BACKED_UP,
            (false, true, false) => said::VERIFIED,
            (_, true, true) => said::NOT_RESTORED,
        },
    };
    l.pick(state).to_string()
}

/// Backing up or restoring: how far it has come over all, each part and
/// where it stands, and a way to stop while stopping breaks nothing. Once
/// it has ended, how, and where to go.
pub fn backup_job(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let job = s.backup_job.as_ref().expect("the backup page shows work");
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    use texts::backup::job as said;
    let icon = if job.restore { Icon::Restore } else { Icon::Backup };
    let writing = job.at.is_some_and(|a| !a.checking);
    let mut y = match &job.outcome {
        None => {
            let (title, detail, done) = match job.at {
                Some(a) => {
                    let (over, passed) = job_progress(job, &a);
                    let total = fmt::bytes(job.plan.iter().map(|(_, n)| n).sum());
                    let pass = Pass::at(job, &a);
                    (pass.doing_part(l, &job.plan[a.item].0), pass.done_of(l, &fmt::bytes(passed), &total), over)
                }
                None if job.restore => (l.pick(said::READING).to_string(), l.pick(said::CHECKING).to_string(), 0.0),
                None => (l.pick(texts::installing::GETTING_READY).to_string(), l.pick(said::SIZING).to_string(), 0.0),
            };
            widgets::progress_card(&mut c, t, f, top, &title, &detail, Some(done))
        }
        Some(end) => {
            let gone = l.pick(if job.restore { texts::installed::NOTHING_WRITTEN } else { said::NOTHING_SAVED });
            let failed = l.pick(if job.restore { said::RESTORE_FAILED } else { said::BACKUP_FAILED });
            let (title, color, detail) = match end {
                BackupEnd::Saved(name) => {
                    let saved = match job.place {
                        Place::Storage => said::saved_to_storage(l, name),
                        Place::UsbDrive => said::saved_to_usb_drive(l, name),
                    };
                    (l.pick(said::BACKUP_COMPLETE), GREEN, saved)
                }
                BackupEnd::Restored { .. } => (l.pick(said::RESTORE_COMPLETE), GREEN, l.pick(said::USES_RESTORED).to_string()),
                BackupEnd::Stopped => (l.pick(texts::common::STOPPED), SLATE, gone.to_string()),
                BackupEnd::Refused(r) => {
                    let title = l.pick(if job.restore { said::CANT_RESTORE } else { said::CANT_BACK_UP });
                    (title, ORANGE, fmt::backup_refusal(l, r, job.restore))
                }
                BackupEnd::Failed(_) if job.restore && writing => (failed, RED, l.pick(said::PARTLY_WRITTEN).to_string()),
                BackupEnd::Failed(_) => (failed, RED, gone.to_string()),
            };
            widgets::list(&mut c, t, f, top, &[standing(title, color, icon, &detail)]).bottom
        }
    };
    match &job.outcome {
        None => {
            let note = match (job.restore, job.at, job.place) {
                (false, _, Place::Storage) => said::BACKUP_KEEP_POWER,
                (false, _, Place::UsbDrive) => said::BACKUP_KEEP_USB_DRIVE,
                (true, Some(a), Place::Storage) if !a.checking => said::RESTORE_KEEP_POWER,
                (true, Some(a), Place::UsbDrive) if !a.checking => said::RESTORE_KEEP_USB_DRIVE,
                (true, _, _) => said::NOTHING_UNTIL_VERIFIED,
            };
            y = widgets::footnote(&mut c, t, f, y, l.pick(note));
            // A restore that has begun writing goes on to its end.
            if !(job.restore && writing) {
                let label = l.pick(if job.stopping { texts::common::STOPPING } else { texts::common::STOP });
                let stop = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(label).trail(Trail::None)]);
                if !job.stopping {
                    out.extend(hits(&stop.rows, &[Action::StopBackup]));
                }
                y = stop.bottom;
            }
        }
        Some(end) => {
            match end {
                BackupEnd::Restored { unmade } if !unmade.is_empty() => {
                    let note = said::users_gone(l, unmade.join(l.pick(texts::list::SEPARATOR)));
                    y = widgets::footnote(&mut c, t, f, y, &note);
                }
                BackupEnd::Failed(why) => y = widgets::footnote(&mut c, t, f, y, why),
                _ => {}
            }
            let (rows, acts): (Vec<Row>, Vec<Action>) = match end {
                BackupEnd::Restored { .. } => (
                    vec![Row::new(l.pick(texts::installed::REBOOT_TO_SYSTEM)).icon(ORANGE, Icon::Power), Row::new(l.pick(texts::common::DONE)).trail(Trail::None)],
                    vec![Action::RebootTo(Target::System), Action::Back],
                ),
                _ => (vec![Row::new(l.pick(texts::common::DONE)).trail(Trail::None)], vec![Action::Back]),
            };
            let next = widgets::list(&mut c, t, f, y + t.m.card_gap, &rows);
            out.extend(hits(&next.rows, &acts));
            y = next.bottom;
        }
    }
    // The parts come after what can be done, which a long list would push
    // off the screen.
    if !job.plan.is_empty() {
        let heading = l.pick(if job.restore { texts::restore::CONTENTS } else { texts::backup::CONTENTS });
        let y0 = widgets::section(&mut c, t, f, y, heading);
        let states: Vec<String> = (0..job.plan.len()).map(|k| part_state(l, job, k)).collect();
        let rows: Vec<Row> = job.plan.iter().zip(&states)
            .map(|((name, _), state)| Row::new(fmt::backup_item_name(l, name)).trail(Trail::Text(state)))
            .collect();
        y = widgets::list(&mut c, t, f, y0, &rows).bottom;
    }
    let title = l.pick(match (&job.outcome, job.restore) {
        (None, restore) => Pass::writing(restore).doing(),
        (Some(BackupEnd::Saved(_)), _) => said::BACKUP_COMPLETE,
        (Some(BackupEnd::Restored { .. }), _) => said::RESTORE_COMPLETE,
        (Some(_), false) => said::BACKUP_INCOMPLETE,
        (Some(_), true) => said::RESTORE_INCOMPLETE,
    });
    Frame { back: job.outcome.is_some(), ..Frame::new(t, fit(c, t, y), out, title, top) }
}

/// Tools for the experienced.
pub fn advanced(cx: &Ctx) -> Frame {
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mut rows = vec![
        Row::new(l.pick(texts::page::TERMINAL)).icon(SLATE, Icon::Terminal),
        Row::new(recovery_protect_title(l)).icon(BLUE, Icon::Shield),
    ];
    let mut actions = vec![Action::Open(Screen::Terminal), Action::Open(Screen::RecoveryProtect)];
    if cx.state.raphael_security {
        rows.push(Row::new("AVB").icon(PURPLE, Icon::Shield));
        rows.push(Row::new("SELinux").icon(GREEN, Icon::Shield));
        actions.extend([Action::Open(Screen::Avb), Action::Open(Screen::Selinux)]);
    }
    rows.push(Row::new(l.pick(texts::page::FILESYSTEMS)).icon(RED, Icon::Mount));
    rows.push(Row::new(l.pick(texts::page::LOGS)).icon(ORANGE, Icon::Log));
    actions.extend([Action::Open(Screen::Filesystems), Action::Open(Screen::Logs)]);
    let tools = widgets::list(&mut c, t, f, top, &rows);
    let mut out = hits(&tools.rows, &actions);
    let mut bottom = tools.bottom;
    if cx.state.raphael_layout.is_some() {
        let restore = widgets::list(&mut c, t, f, bottom + t.m.card_gap, &[
            Row::new(gpt_restore_title(l)).icon(RED, Icon::Layers),
        ]);
        out.extend(hits(&restore.rows, &[Action::Open(Screen::GptRestore)]));
        bottom = restore.bottom;
    }
    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::page::ADVANCED), top)
}

fn avb(cx: &Ctx) -> Frame {
    let (t, f, s, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = t.m.content_top;
    let mut actions = Vec::new();
    let bottom = match &s.avb {
        Some(Ok(status)) => {
            let check = |on| if on { lang.among("已开启", "已開啟", "Enabled") } else { lang.among("已关闭", "已關閉", "Disabled") };
            let lock = match status.unlocked {
                Some(true) => lang.among("已解锁", "已解鎖", "Unlocked"),
                Some(false) => lang.among("已锁定", "已鎖定", "Locked"),
                None => lang.among("未知", "未知", "Unknown"),
            };
            let mut y = widgets::info_card(&mut canvas, t, f, top, &[
                (lang.among("启动加载器", "開機載入器", "Bootloader"), lock.into()),
                (lang.among("镜像验证", "映像驗證", "Verification"), check(status.checks.verification).into()),
                ("dm-verity", check(status.checks.verity).into()),
            ]);
            if status.can_disable() {
                y = widgets::footnote(&mut canvas, t, f, y, lang.among(
                    "关闭会降低启动和文件系统完整性保护，重启后生效。",
                    "關閉會降低開機和檔案系統完整性保護，重新啟動後生效。",
                    "Disabling AVB weakens boot and filesystem integrity protection after reboot.",
                ));
                let (label, danger) = confirm_label(Confirm::DisableAvb, s);
                let track = widgets::confirm(&mut canvas, t, f, y + t.m.card_gap, label, danger, s.confirm);
                actions.push(Hit { rect: track, action: Action::Confirm(Confirm::DisableAvb) });
                track.y + track.h
            } else if status.checks.verity || status.checks.verification {
                widgets::footnote(&mut canvas, t, f, y, lang.among(
                    "关闭 AVB 需要确认启动加载器已解锁。",
                    "關閉 AVB 需要確認開機載入器已解鎖。",
                    "Disabling AVB requires a confirmed unlocked bootloader.",
                ))
            } else {
                widgets::footnote(&mut canvas, t, f, y, lang.among(
                    "以上为 vbmeta 中的设置，重启时应用。",
                    "以上為 vbmeta 中的設定，重新啟動時套用。",
                    "These settings are stored in vbmeta and applied at boot.",
                ))
            }
        }
        Some(Err(error)) => widgets::footnote(&mut canvas, t, f, top, error),
        None => widgets::footnote(&mut canvas, t, f, top, lang.pick(texts::installing::GETTING_READY)),
    };
    Frame::new(t, fit(canvas, t, bottom), actions, "AVB", top)
}

fn recovery_protect_title(lang: Lang) -> &'static str {
    lang.among("原厂防覆盖", "原廠防覆蓋", "Stock recovery protection")
}

fn recovery_protect(cx: &Ctx) -> Frame {
    let (t, f, s, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = t.m.content_top;
    let mut actions = Vec::new();

    let switches = widgets::list(&mut canvas, t, f, top, &[
        Row::new(lang.among("防原厂 Recovery 覆盖", "防原廠 Recovery 覆蓋", "Prevent stock recovery overwrite"))
            .subtitle(lang.among(
                "刷机后和重启系统前自动屏蔽 install-recovery / recovery-from-boot",
                "刷機後與重新啟動系統前自動停用 install-recovery / recovery-from-boot",
                "Neutralize install-recovery / recovery-from-boot after flashing and before boot",
            ))
            .trail(Trail::Switch(s.prevent_stock_recovery)),
        Row::new(lang.among("刷机后自动关闭 AVB 2.0", "刷機後自動關閉 AVB 2.0", "Auto-disable AVB 2.0 (vbmeta)"))
            .subtitle(lang.among(
                "刷机后和重启系统前自动关闭 vbmeta 的验证与 dm-verity",
                "刷機後與重新啟動系統前自動關閉 vbmeta 的驗證與 dm-verity",
                "Disable vbmeta verification and dm-verity after flashing and before boot",
            ))
            .trail(Trail::Switch(s.auto_disable_avb)),
    ]);
    actions.extend(hits(&switches.rows, &[
        Action::Toggle(Switch::PreventStockRecovery),
        Action::Toggle(Switch::AutoDisableAvb),
    ]));

    let mut y = switches.bottom + t.m.card_gap;
    y = match &s.recovery_protect {
        Some(Ok(status)) => {
            let lock = match status.unlocked {
                Some(true) => lang.among("已解锁", "已解鎖", "Unlocked"),
                Some(false) => lang.among("已锁定", "已鎖定", "Locked"),
                None => lang.among("未知", "未知", "Unknown"),
            };
            let rec_state = if !status.rom_mounted {
                lang.among("未挂载系统分区", "未掛載系統分割區", "ROM not mounted").to_string()
            } else if status.recovery_files_found > 0 {
                match lang {
                    Lang::Hans => format!("发现 {} 个待屏蔽文件", status.recovery_files_found),
                    Lang::Hant => format!("發現 {} 個待停用檔案", status.recovery_files_found),
                    _ => format!("{} active file(s) found", status.recovery_files_found),
                }
            } else if status.recovery_files_neutralized > 0 {
                match lang {
                    Lang::Hans => format!("已屏蔽 {} 个文件", status.recovery_files_neutralized),
                    Lang::Hant => format!("已停用 {} 個檔案", status.recovery_files_neutralized),
                    _ => format!("{} file(s) neutralized", status.recovery_files_neutralized),
                }
            } else {
                lang.among("未发现覆盖脚本", "未發現覆蓋腳本", "No overwrite files found").to_string()
            };
            let avb_state = if status.avb_targets == 0 {
                lang.among("未检测到 vbmeta", "未偵測到 vbmeta", "No vbmeta detected")
            } else if status.avb_enabled {
                lang.among("已开启（待关闭）", "已開啟（待關閉）", "Enabled")
            } else {
                lang.among("已关闭", "已關閉", "Disabled")
            };
            widgets::info_card(&mut canvas, t, f, y, &[
                (lang.among("启动加载器", "開機載入器", "Bootloader"), lock.into()),
                (lang.among("原厂恢复脚本", "原廠還原腳本", "Stock recovery hooks"), rec_state),
                ("AVB 2.0 (vbmeta)", avb_state.into()),
            ])
        }
        Some(Err(error)) => widgets::footnote(&mut canvas, t, f, y, error),
        None => widgets::footnote(&mut canvas, t, f, y, lang.pick(texts::installing::GETTING_READY)),
    };

    y = widgets::footnote(&mut canvas, t, f, y, lang.among(
        "开启的保护项会在刷机完成与重启系统前自动执行，也可在下方立即手动执行。",
        "開啟的保護項會在刷機完成與重新啟動系統前自動執行，也可在下方立即手動執行。",
        "Enabled protections run automatically after flashing and before rebooting to system, or immediately below.",
    ));

    let bottom = if s.prevent_stock_recovery || s.auto_disable_avb {
        let (label, danger) = confirm_label(Confirm::RunRecoveryProtect, s);
        let track = widgets::confirm(&mut canvas, t, f, y + t.m.card_gap, label, danger, s.confirm);
        actions.push(Hit { rect: track, action: Action::Confirm(Confirm::RunRecoveryProtect) });
        track.y + track.h
    } else {
        y
    };
    Frame::new(t, fit(canvas, t, bottom), actions, recovery_protect_title(lang), top)
}

fn selinux(cx: &Ctx) -> Frame {
    let (t, f, s, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = t.m.content_top;
    let mut actions = Vec::new();
    let mut bottom = match &s.selinux {
        Some(Ok(enforcing)) => {
            let mode = if *enforcing { "Enforcing" } else { "Permissive" };
            let y = widgets::info_card(&mut canvas, t, f, top, &[
                (lang.among("Recovery 模式", "Recovery 模式", "Recovery mode"), mode.into()),
            ]);
            let y = widgets::footnote(&mut canvas, t, f, y, lang.among(
                "切换仅在本次 Recovery 会话中生效。",
                "切換僅在本次 Recovery 工作階段生效。",
                "The mode applies to this Recovery session.",
            ));
            let confirm = Confirm::SetSelinux(!enforcing);
            let (label, danger) = confirm_label(confirm, s);
            let track = widgets::confirm(&mut canvas, t, f, y + t.m.card_gap, label, danger, s.confirm);
            actions.push(Hit { rect: track, action: Action::Confirm(confirm) });
            track.y + track.h
        }
        Some(Err(error)) => widgets::footnote(&mut canvas, t, f, top, error),
        None => widgets::footnote(&mut canvas, t, f, top, lang.pick(texts::installing::GETTING_READY)),
    };
    let repair = widgets::list(&mut canvas, t, f, bottom + t.m.card_gap, &[
        Row::new(lang.pick(texts::page::RELABEL)).icon(PURPLE, Icon::Shield),
    ]);
    actions.extend(hits(&repair.rows, &[Action::Open(Screen::Relabel)]));
    bottom = repair.bottom;
    Frame::new(t, fit(canvas, t, bottom), actions, "SELinux", top)
}

fn gpt_restore_title(lang: Lang) -> &'static str {
    lang.among("还原分区表", "還原分割區表", "Restore partition table")
}

fn gpt_restore(cx: &Ctx) -> Frame {
    let (t, f, s, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = t.m.content_top;
    let mut actions = Vec::new();
    let mut bottom = widgets::paragraph(&mut canvas, t, f, top, lang.among(
        "用于给 Mindows、HaikOS 等改变分区的行为恢复 Data 空间。",
        "用於恢復被 Mindows、HaikOS 等重新分割占用的 Data 空間。",
        "Recover Data space after repartitioning for Mindows, HaikOS, or similar systems.",
    ));
    if let Some(Ok(info)) = &s.gpt_restore {
        let (message, color, icon) = if info.already_stock {
            (lang.among("分区表无误", "分割區表無誤", "Partition table is correct"), GREEN, Icon::Check)
        } else {
            (lang.among("分区表需要还原", "分割區表需要還原", "Partition table needs restoration"), ORANGE, Icon::Question)
        };
        bottom = widgets::list(&mut canvas, t, f, bottom + t.m.card_gap, &[
            Row::new(message).icon(color, icon).trail(Trail::None),
        ]).bottom;
    }
    match &s.gpt_restore {
        Some(Ok(info)) if info.already_stock => {
            let home = widgets::list(&mut canvas, t, f, bottom + t.m.card_gap, &[
                Row::new(lang.pick(texts::afterwards::BACK_HOME)).trail(Trail::None),
            ]);
            actions.extend(hits(&home.rows, &[Action::Dismiss]));
            bottom = home.bottom;
        }
        Some(Ok(info)) => {
            let detected = info.detected.map_or_else(|| lang.among("未识别", "未辨識", "Unknown").into(), |size| format!("{size} GB"));
            let physical = fmt::file_size(info.bytes);
            let facts = [(lang.among("物理 UFS 容量", "實體 UFS 容量", "Physical UFS size"), physical)];
            bottom = widgets::info_card(&mut canvas, t, f, bottom + t.m.card_gap, &facts);
            let manual = s.gpt_capacity.map(|capacity| format!("{capacity} GB"));
            let row = Row::new(lang.among("分区容量", "分割區容量", "Partition capacity"));
            let rows = [match manual.as_deref() {
                Some(capacity) => row.trail(Trail::Value(capacity)),
                None => row.subtitle(&detected).trail(Trail::Value(lang.among("自动识别", "自動辨識", "Automatic"))),
            }];
            let list = widgets::list(&mut canvas, t, f, bottom + t.m.card_gap, &rows);
            actions.extend(hits(&list.rows, &[Action::OpenChoice(crate::app::ChoiceMenu::GptRestore)]));
            bottom = list.bottom;
            if s.gpt_restore_choice().is_some() {
                bottom = widgets::paragraph(&mut canvas, t, f, bottom + t.m.card_gap, lang.among(
                    "此操作会删除自定义分区。重启 Recovery 后将格式化 Data 和 Metadata，清除 System、Vendor 和 Cust 的文件系统头。请先备份，再安装适用的静态分区 ROM。",
                    "此操作會刪除自訂分割區。重新啟動 Recovery 後將格式化 Data 和 Metadata，清除 System、Vendor 和 Cust 的檔案系統標頭。請先備份，再安裝適用的靜態分割區 ROM。",
                    "This removes custom partitions. Restarting Recovery formats Data and Metadata and clears System, Vendor and Cust filesystem headers. Back up first, then install a compatible static-layout ROM.",
                ));
                let (label, danger) = confirm_label(Confirm::RestoreGpt, s);
                let track = widgets::confirm(&mut canvas, t, f, bottom + t.m.card_gap, label, danger, s.confirm);
                actions.push(Hit { rect: track, action: Action::Confirm(Confirm::RestoreGpt) });
                bottom = track.y + track.h;
            } else {
                bottom = widgets::footnote(&mut canvas, t, f, bottom, lang.among("请选择与实际 UFS 容量匹配的规格。", "請選擇與實際 UFS 容量相符的規格。", "Select a capacity matching the physical UFS device."));
            }
        }
        Some(Err(why)) => bottom = widgets::footnote(&mut canvas, t, f, bottom, why),
        None => bottom = widgets::footnote(&mut canvas, t, f, bottom, lang.pick(texts::installing::GETTING_READY)),
    }
    Frame::new(t, fit(canvas, t, bottom), actions, gpt_restore_title(lang), top)
}

/// Giving the data partition's files the SELinux labels the installed
/// system's rules give them: what it does, and a swipe to start it; then
/// how far it has come, a way to stop it, and how it ended.
pub fn relabel(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let title = l.pick(texts::page::RELABEL);
    let Some(job) = &s.relabel else {
        let mut y = widgets::paragraph(&mut c, t, f, top, l.pick(texts::relabel::WHAT));
        let note = match s.data {
            Data::Open | Data::Mounted | Data::Locked { .. } => None,
            Data::Erased => Some(texts::relabel::DATA_ERASED),
            Data::Closed | Data::Opening | Data::Failed(_) => Some(texts::relabel::OPEN_FIRST),
        };
        if let Some(note) = note {
            y = widgets::footnote(&mut c, t, f, y, l.pick(note));
        }
        let (label, danger) = confirm_label(Confirm::Relabel, cx.state);
        let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::Relabel) });
        return Frame::new(t, c, out, title, top);
    };
    let repair = Verb::of(&crate::app::PartKind::Repair);
    let heading = match &job.outcome {
        None => repair.going(l),
        Some(JobEnd::Done) => repair.complete(l),
        Some(JobEnd::Stopped) => l.pick(texts::common::STOPPED).into(),
        Some(JobEnd::Failed(_)) => repair.failed(l),
    };
    let detail = match (job.total, job.checked) {
        (0, _) if job.outcome.is_none() => l.pick(texts::installing::GETTING_READY).to_string(),
        (total, checked) => texts::relabel::checked(l, checked, total),
    };
    let y = widgets::progress_card(&mut c, t, f, top, &heading, &detail, Some(share(job.checked, job.total)));
    match &job.outcome {
        None => {
            let label = l.pick(if job.stopping { texts::common::STOPPING } else { texts::common::STOP });
            let stop = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(label).trail(Trail::None)]);
            if !job.stopping {
                out.extend(hits(&stop.rows, &[Action::StopRelabel]));
            }
        }
        Some(end) => {
            let changed = job.changed;
            let note = match end {
                JobEnd::Done if changed == 0 => l.pick(texts::relabel::NOTHING_NEEDED).to_string(),
                JobEnd::Done => texts::relabel::changed(l, changed),
                JobEnd::Stopped => texts::relabel::stopped(l, changed),
                JobEnd::Failed(why) => texts::relabel::failed(l, why),
            };
            let y = widgets::footnote(&mut c, t, f, y, &note);
            let finish = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::common::DONE)).trail(Trail::None)]);
            out.extend(hits(&finish.rows, &[Action::Back]));
        }
    }
    Frame { back: job.outcome.is_some(), ..Frame::new(t, c, out, title, top) }
}

/// The partitions whose filesystems can be repaired or made afresh as
/// another, each with what it holds and its size.
pub fn filesystems(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::mount::PARTITIONS));
    let bottom = match &s.filesystems {
        None => widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::filesystems::READING)).trail(Trail::None)]).bottom,
        Some(Err(why)) => {
            let y = widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::mount::UNREADABLE)).trail(Trail::None)]).bottom;
            widgets::footnote(&mut c, t, f, y, why)
        }
        Some(Ok(rows)) if rows.is_empty() => widgets::list(&mut c, t, f, y, &[Row::new(l.pick(texts::filesystems::NONE)).trail(Trail::None)]).bottom,
        Some(Ok(rows)) => {
            let subs: Vec<String> = rows.iter().map(|r| format!("{} · {}", fs_held(l, r, &s.data), fmt::bytes(r.size))).collect();
            let shown: Vec<Row> = rows.iter().zip(&subs).map(|(r, sub)| Row::new(&r.name).subtitle(sub)).collect();
            let list = widgets::list(&mut c, t, f, y, &shown);
            out.extend(hits(&list.rows, &(0..rows.len()).map(Action::OpenFilesystem).collect::<Vec<_>>()));
            widgets::footnote(&mut c, t, f, list.bottom, l.pick(texts::filesystems::NOTE))
        }
    };
    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::page::FILESYSTEMS), top)
}

/// What a partition holds, as its row and page name it: the data
/// partition's is read only once it is open, and until then the row says
/// where it stands, as the home page does.
fn fs_held(l: Lang, row: &FsRow, data: &Data) -> String {
    match (&row.filesystem, row.name == DATA_PARTITION) {
        (Some(filesystem), _) => filesystem.clone(),
        (None, true) => fmt::data(l, data).into(),
        (None, false) if row.inspect_only && row.mount_point == "—" => l.pick(crate::texts::ext::NOT_APPLICABLE).into(),
        (None, false) => l.pick(texts::filesystems::UNRECOGNIZED).into(),
    }
}

/// One partition: what it holds, what can be done to it, and a swipe to do
/// what is chosen.
pub fn filesystem(cx: &Ctx, wipe_only: bool) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let Some(Ok(rows)) = &s.filesystems else { unreachable!("a partition's page opens from the list read") };
    let row = &rows[s.fs_chosen];
    let data = row.name == DATA_PARTITION;
    let facts = [
        (l.pick(texts::filesystems::MOUNT_POINT), row.mount_point.clone()),
        (l.pick(texts::filesystems::FILESYSTEM), fs_held(l, row, &s.data)),
        (l.pick(texts::common::SIZE), fmt::bytes(row.size)),
    ];
    let y = widgets::info_card(&mut c, t, f, top, &facts);
    if row.inspect_only {
        let note = l.pick(crate::texts::ext::FS_INSPECT_ONLY);
        let y = widgets::footnote(&mut c, t, f, y, note);
        return Frame::new(t, fit(c, t, y), out, l.pick(texts::page::FILESYSTEMS), top);
    }
    let y = widgets::section(&mut c, t, f, y, l.pick(texts::common::ACTIONS));
    let chosen = |action: &FsAction| s.fs_action == *action;
    let remakes: Vec<String> = row.others.iter().map(|fs| if wipe_only || row.format_only() || row.filesystem.as_ref() == Some(fs) {
        format!("{} ({fs})", l.pick(crate::texts::ext::ERASE_AND_FORMAT))
    } else { texts::filesystems::change_to(l, fs) }).collect();
    let made: Vec<String> = row.others.iter().map(|_| remade(row, s)).collect();
    let repair = Row::new(l.pick(texts::filesystems::REPAIR))
        .subtitle(l.pick(texts::filesystems::REPAIR_NOTE))
        .trail(Trail::Check(chosen(&FsAction::Repair)));
    let format_only = wipe_only || row.format_only();
    let mut shown = if format_only { Vec::new() } else { vec![repair] };
    let mut actions = if format_only { Vec::new() } else { vec![Action::ChooseFs(FsChoice::Repair)] };
    for (k, fs) in row.others.iter().enumerate() {
        shown.push(Row::new(&remakes[k]).subtitle(&made[k]).trail(Trail::Check(chosen(&FsAction::Remake(fs.clone())))));
        actions.push(Action::ChooseFs(FsChoice::Remake(k)));
    }
    let list = widgets::list(&mut c, t, f, y, &shown);
    out.extend(hits(&list.rows, &actions));
    let mut y = list.bottom;
    if row.others.is_empty() {
        y = widgets::footnote(&mut c, t, f, y, l.pick(texts::filesystems::CANT_CHANGE));
    }
    if data {
        y = widgets::footnote(&mut c, t, f, y, l.pick(texts::filesystems::DATA_CLOSES));
    }
    if !row.others.is_empty() {
        y = widgets::footnote(&mut c, t, f, y, l.pick(texts::filesystems::CANT_UNDO));
    }
    if format_only {
        y = widgets::footnote(&mut c, t, f, y, l.pick(crate::texts::ext::FS_UNMOUNT_ROM_NOTE));
    }
    if wipe_only {
        y = widgets::footnote(&mut c, t, f, y, l.among(
            "清除 ROM 分区可能导致系统无法启动。", "清除 ROM 分割區可能導致系統無法啟動。",
            "Erasing ROM partitions can prevent Android from starting."));
        if s.fs_action == FsAction::Repair {
            return Frame::new(t, fit(c, t, y), out, row.name.clone(), top);
        }
        let label = l.among("滑动格式化", "滑動格式化", "Swipe to format");
        let track = widgets::confirm(&mut c, t, f, y + t.m.card_gap, label, true, s.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::Filesystem) });
        return Frame::new(t, fit(c, t, track.y + track.h), out, row.name.clone(), top);
    }
    let (label, danger) = confirm_label(Confirm::Filesystem, s);
    let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::Filesystem) });
    Frame::new(t, fit(c, t, track.y + track.h), out, partition_title(l, &row.name), top)
}

/// The title of the page of a partition the filesystem page lists.
fn partition_title(l: Lang, name: &str) -> &'static str {
    l.pick(match name {
        DATA_PARTITION => texts::wipe::part::DATA,
        "metadata" => texts::wipe::part::METADATA,
        "cache" => texts::wipe::part::CACHE,
        _ => texts::flash::PARTITION,
    })
}

/// What making `row` afresh as another filesystem erases: the data
/// partition goes as a factory reset goes, with /metadata and the cache
/// partition beside it.
fn remade(row: &FsRow, s: &State) -> String {
    match (row.name == DATA_PARTITION, s.cache_partition) {
        (true, true) => s.lang.pick(texts::filesystems::FORMATS_DATA_AND_CACHE).into(),
        (true, false) => s.lang.pick(texts::filesystems::FORMATS_DATA).into(),
        (false, _) => texts::filesystems::formats(s.lang, &row.name),
    }
}

/// Work on whole partitions: each partition and where it stands, what the
/// program said of the last, and once it has ended, how. What the system
/// asked for leaves on its own once it went through every partition, and
/// offers where to go otherwise; what the user chose goes back to its page.
pub fn part_work(cx: &Ctx) -> Frame {
    use crate::app::{ItemEnd, ItemState, PartKind};
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let work = s.part_work.as_ref().expect("the page of partition work shows work");
    if work.kind == PartKind::SwitchLayout {
        return layout_progress(cx, work);
    }
    if let PartKind::BootSwitch(target) = &work.kind {
        return boot_switch_progress(cx, work, target);
    }
    let mut c = long_page(cx);
    let (mut out, mut rows) = (Vec::new(), None);
    let top = t.m.content_top;
    let verb = Verb::of(&work.kind);
    // Work on one partition fails; work through several may get partway.
    let (title, several) = match &work.kind {
        PartKind::Disable => (texts::parts::title::WIPE, true),
        PartKind::Unshare => (texts::parts::title::UNSHARE, true),
        PartKind::Repair => (texts::parts::title::REPAIR, false),
        PartKind::Remake(_) => (texts::parts::title::FORMAT, false),
        PartKind::SwitchLayout | PartKind::BootSwitch(_) => unreachable!(),
    };
    let failed = |state: &ItemState| matches!(state, ItemState::Ended(ItemEnd::Failed(_)));
    let short = matches!(work.outcome, Some(Err(_))) || work.items.iter().any(|(_, state)| failed(state));
    let heading = match (&work.outcome, short, several) {
        (None, _, _) => verb.going(l),
        (Some(_), false, _) => verb.complete(l),
        (Some(_), true, true) => verb.incomplete(l),
        (Some(_), true, false) => verb.failed(l),
    };
    let mut y = widgets::section_first(&mut c, t, f, top, &heading);
    if !work.items.is_empty() {
        let states: Vec<String> = work
            .items
            .iter()
            .map(|(_, state)| match state {
                ItemState::Waiting if work.outcome.is_some() => verb.not_done(l),
                ItemState::Waiting => l.pick(texts::common::WAITING).into(),
                ItemState::Working => verb.going(l),
                ItemState::Ended(end) => fmt::item_end(l, end, verb),
            })
            .collect();
        let held: Vec<Option<&str>> = work
            .items
            .iter()
            .map(|(_, state)| match state {
                ItemState::Ended(ItemEnd::NotShared(fs)) if !fs.is_empty() => Some(fs.as_str()),
                _ => None,
            })
            .collect();
        let shown: Vec<Row> = work
            .items
            .iter()
            .zip(&states)
            .zip(&held)
            .map(|(((name, _), state), held)| {
                let row = Row::new(name).trail(Trail::Text(state));
                match held {
                    Some(fs) => row.subtitle(fs),
                    None => row,
                }
            })
            .collect();
        y = widgets::list(&mut c, t, f, y, &shown).bottom;
    }
    let leaving = match s.asked.shutdown_after {
        true => texts::parts::leaving::POWER_OFF,
        false => texts::parts::leaving::REBOOT,
    };
    let mut notes: Vec<String> = Vec::new();
    match &work.outcome {
        None if work.asked => notes.push(l.pick(leaving).into()),
        None => notes.push(verb.hold_on(l)),
        Some(Err(stop)) => {
            let (what, detail) = fmt::part_stop(l, stop, &cx.info.codename);
            notes.push(what);
            notes.extend(detail);
        }
        Some(Ok(())) => {}
    }
    for (name, state) in &work.items {
        if let ItemState::Ended(ItemEnd::Failed(Some(why))) = state {
            notes.push(texts::common::with_reason(l, verb.failed_on(l, name), why));
        }
    }
    for note in &notes {
        y = widgets::footnote(&mut c, t, f, y, note);
    }
    if let (true, Some(reason)) = (work.asked, &s.asked.reason) {
        y = widgets::info_card(&mut c, t, f, y + t.m.dp(12.0), &[(l.pick(texts::installing::REASON), reason.clone())]);
    }
    match (&work.outcome, work.asked) {
        (None, _) => {}
        (Some(_), true) if !short => {}
        // The system's work ran without the slot's partitions, which going
        // on in the recovery brings up first, as leaving fastboot does.
        (Some(_), true) => {
            let below = widgets::section(&mut c, t, f, y, l.pick(texts::common::ACTIONS));
            let rows: Vec<Row> = AFTERWARDS.iter().map(|&(title, _)| Row::new(l.pick(title)).trail(Trail::None)).collect();
            let actions = AFTERWARDS.map(|(_, action)| if action == Action::Dismiss { Action::EnterRecovery } else { action });
            let choices = widgets::list(&mut c, t, f, below, &rows);
            out.extend(hits(&choices.rows, &actions));
            y = choices.bottom;
        }
        (Some(_), false) => {
            let finish = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::common::DONE)).trail(Trail::None)]);
            out.extend(hits(&finish.rows, &[Action::Back]));
            y = finish.bottom;
        }
    }
    if !work.output.is_empty() {
        let below = widgets::section(&mut c, t, f, y, l.pick(texts::parts::OUTPUT));
        rows = Some(Rows { edges: widgets::output_edges(&c, t, f, below, &work.output), action: None });
        y = below;
    }
    let back = work.outcome.is_some() && !work.asked;
    Frame { rows, back, ..Frame::new(t, fit(c, t, y), out, l.pick(title), top) }
}

fn boot_switch_progress(cx: &Ctx, work: &crate::app::PartWork, target: &str) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let stages = [
        l.pick(crate::texts::ext::CHECKING_TARGET_IMGS),
        l.pick(crate::texts::ext::PREPARING_ROLLBACK),
        l.pick(crate::texts::ext::WRITING_VERIFYING_BOOT),
    ];
    let phase = work.layout_stage.min(stages.len() - 1);
    let (detail, progress) = match &work.outcome {
        None => (stages[phase], Some(phase as f32 / stages.len() as f32)),
        Some(Ok(())) => (l.pick(crate::texts::ext::VERIFIED_RESTARTING), Some(1.0)),
        Some(Err(_)) => (l.pick(crate::texts::ext::SWITCH_FAILED_NO_REBOOT), None),
    };
    let mut y = widgets::progress_card(&mut c, t, f, top, target, detail, progress);
    let mut actions = Vec::new();
    let back = matches!(&work.outcome, Some(Err(_))) && !s.boot_switch_recovery_only;
    if let Some(Err(stop)) = &work.outcome {
        let (message, reason) = fmt::part_stop(l, stop, &cx.info.codename);
        y = widgets::footnote(&mut c, t, f, y, &message);
        if let Some(reason) = reason {
            y = widgets::footnote(&mut c, t, f, y, &reason);
        }
        let (label, action) = if back { (l.pick(texts::common::DONE), Action::Back) }
            else { (l.pick(texts::reboot::target::RECOVERY), Action::RebootTo(Target::Recovery)) };
        let row = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(label).trail(Trail::None)]);
        actions = hits(&row.rows, &[action]);
        y = row.bottom;
    }
    Frame { back, ..Frame::new(t, fit(c, t, y), actions, boot_switch_title(l), top) }
}

fn layout_progress(cx: &Ctx, work: &crate::app::PartWork) -> Frame {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let title = lang.pick(crate::texts::ext::CHANGE_PARTITIONS);
    let stages = [
        lang.pick(crate::texts::ext::CHECKING_UNMOUNTING),
        lang.pick(crate::texts::ext::FORMATTING_DATA),
        lang.pick(crate::texts::ext::PREPARING_METADATA),
        lang.pick(crate::texts::ext::WRITING_PART_HEADERS),
        lang.pick(crate::texts::ext::VERIFYING_LAYOUT),
    ];
    let phase = work.layout_stage.min(stages.len() - 1);
    let (heading, detail, progress) = match &work.outcome {
        None => (title, stages[phase], phase as f32 / stages.len() as f32),
        Some(Ok(())) => (lang.pick(crate::texts::ext::WRITTEN_RESTART_REQ),
            lang.pick(crate::texts::ext::RESTARTING_RECOVERY), 1.0),
        Some(Err(_)) => (lang.pick(crate::texts::ext::PART_CHANGE_FAILED), stages[phase],
            phase as f32 / stages.len() as f32),
    };
    let mut bottom = widgets::progress_card(&mut canvas, theme, fonts, top, heading, detail, Some(progress));
    let mut actions = Vec::new();
    if let Some(Err(stop)) = &work.outcome {
        let (message, reason) = fmt::part_stop(lang, stop, &cx.info.codename);
        bottom = widgets::footnote(&mut canvas, theme, fonts, bottom, &message);
        if let Some(reason) = reason {
            bottom = widgets::footnote(&mut canvas, theme, fonts, bottom, &reason);
        }
        let restart = [Row::new(lang.pick(texts::reboot::target::RECOVERY)).trail(Trail::None)];
        let row = widgets::list(&mut canvas, theme, fonts, bottom + theme.m.card_gap, &restart);
        actions = hits(&row.rows, &[Action::RebootTo(Target::Recovery)]);
        bottom = row.bottom;
    }
    Frame::new(theme, fit(canvas, theme, bottom), actions, title, top)
}

/// What a progress card says of a download, and the share of it done:
/// what an earlier download left being checked, or the rest coming at
/// `rate` bytes a second.
fn downloaded(l: Lang, progress: Progress, rate: u64) -> (&'static str, String, Option<f32>) {
    match progress {
        Progress::Checking { done, total } => (l.pick(texts::update::CHECKING_PART), format!("{} / {}", fmt::file_size(done), fmt::file_size(total)), Some(share(done, total))),
        Progress::Downloading { done, total } => (
            l.pick(texts::update::DOWNLOADING),
            format!("{} / {} · {}/s", fmt::file_size(done), fmt::file_size(total), fmt::file_size(rate)),
            Some(share(done, total)),
        ),
    }
}

/// Skyward's own update: the build running now; Skyward's newest release
/// on GitHub, and updating to it; then what to note before updating.
pub fn skyward_update(cx: &Ctx) -> Frame {
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mut out = Vec::new();
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::common::THIS_PHONE));
    let y = widgets::info_card(&mut c, t, f, y, &[(l.pick(texts::update::CURRENT_VERSION), VERSION.to_string())]);
    let y = widgets::section(&mut c, t, f, y, l.pick(texts::update::ONLINE));
    let channel = skyward_channel_name(l, cx.state.skyward_channel);
    let changeable = cx.state.can_change_skyward_channel();
    let row = Row::new(skyward_channel_title(l)).trail(if changeable { Trail::Value(channel) } else { Trail::Text(channel) });
    let channels = widgets::list(&mut c, t, f, y, &[row]);
    if changeable {
        out.extend(hits(&channels.rows, &[Action::OpenChoice(crate::app::ChoiceMenu::SkywardChannel)]));
    }
    let y = skyward_online(&mut c, cx, channels.bottom + t.m.card_gap, &mut out);
    let destination = match l {
        Lang::Hans => "更新将写入本机的 Recovery 分区。",
        Lang::Hant => "更新將寫入本機的 Recovery 分割區。",
        _ => "The update is written to this phone's recovery partition.",
    };
    let points = [l.pick(texts::skyward_update::FROM_GITHUB), destination, l.pick(texts::skyward_update::REBOOT_TO_USE)];
    let y = widgets::notes(&mut c, t, f, y + t.m.card_gap, l.pick(texts::common::NOTES), &points);
    Frame::new(t, fit(c, t, y), out, l.pick(texts::page::SKYWARD_UPDATE), top)
}

fn skyward_channel_title(lang: Lang) -> &'static str {
    lang.among("更新通道", "更新管道", "Update channel")
}

fn skyward_channel_name(lang: Lang, channel: UpdateChannel) -> &'static str {
    match channel {
        UpdateChannel::Stable => lang.among("正式版", "正式版", "Stable"),
        UpdateChannel::Test => lang.among("测试版", "測試版", "Test"),
    }
}

/// Asking GitHub for Skyward's newest release, then updating to it: its
/// build for the phone downloaded and written into the recovery partitions,
/// how far that has come, and how it ended.
fn skyward_online(c: &mut Canvas, cx: &Ctx, y: f32, out: &mut Vec<Hit>) -> f32 {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let gap = t.m.card_gap;
    let newest = match &s.skyward_check {
        SkywardCheck::Asking => return widgets::list(c, t, f, y, &[Row::new(l.pick(texts::update::CHECKING)).trail(Trail::None)]).bottom,
        SkywardCheck::Answered(n) => n,
        other => {
            let mut row = Row::new(l.pick(texts::update::CHECK));
            if s.wlan_needs_rom {
                row = row.subtitle(wlan_needs_rom(l)).trail(Trail::None);
            } else if !s.online() {
                row = row.subtitle(l.pick(texts::update::WLAN_FIRST));
            }
            let check = widgets::list(c, t, f, y, &[row]);
            if !s.wlan_needs_rom {
                out.extend(hits(&check.rows, &[Action::CheckSkyward]));
            }
            return match other {
                SkywardCheck::Failed(why) => widgets::footnote(c, t, f, check.bottom, &fmt::unanswered(l, why)),
                _ => check.bottom,
            };
        }
    };
    if !newest.newer && (s.raphael_retrofit || s.raphael_layout.is_some()) {
        let title = match l {
            Lang::Hans => "没有可用的在线更新",
            Lang::Hant => "沒有可用的線上更新",
            _ => "No online update available",
        };
        let row = Row::new(l.pick(texts::update::CHECK));
        let status = Row::new(title).icon(GREEN, Icon::Install).trail(Trail::None);
        let rows = widgets::list(c, t, f, y, &[status, row]);
        out.extend(hits(&rows.rows[1..], &[Action::CheckSkyward]));
        return rows.bottom;
    }
    let version = &newest.version;
    let (title, detail) = match (newest.newer, &newest.build) {
        (true, Some(build)) => (texts::update::new_version_named(l, version), texts::skyward_update::package(l, fmt::file_size(build.size))),
        (true, None) => (texts::update::new_version_named(l, version), l.pick(texts::skyward_update::NO_PACKAGE).to_string()),
        (false, _) => (l.pick(texts::update::UP_TO_DATE).to_string(), texts::skyward_update::newest_is(l, version)),
    };
    let y = widgets::list(c, t, f, y, &[Row::new(&title).icon(GREEN, Icon::Install).subtitle(&detail).trail(Trail::None)]).bottom;
    if !newest.newer || newest.build.is_none() {
        return y;
    }
    match &s.skyward_job {
        Some(job) if job.outcome.is_none() => {
            let (heading, detail, share) = match job.stage {
                None => (l.pick(texts::installing::GETTING_READY), String::new(), None),
                Some(SkywardStage::Download(p)) => downloaded(l, p, job.rate),
                Some(SkywardStage::Write { done, total }) => {
                    let part = share(done, total);
                    (l.pick(texts::skyward_update::WRITING), texts::common::share_done(l, percent(part)), Some(part))
                }
            };
            let y = widgets::progress_card(c, t, f, y + gap, heading, &detail, share);
            if matches!(job.stage, Some(SkywardStage::Write { .. })) {
                return widgets::footnote(c, t, f, y, l.pick(texts::skyward_update::KEEP_POWER));
            }
            let stop = widgets::list(c, t, f, y + gap, &[Row::new(l.pick(if job.stopping { texts::common::STOPPING } else { texts::common::STOP })).trail(Trail::None)]);
            if !job.stopping {
                out.extend(hits(&stop.rows, &[Action::StopSkywardUpdate]));
            }
            stop.bottom
        }
        Some(SkywardJob { outcome: Some(SkywardEnd::Updated), .. }) => {
            let detail = match l {
                Lang::Hans => format!("已将 {version} 写入 Recovery 分区并校验。"),
                Lang::Hant => format!("已將 {version} 寫入 Recovery 分割區並驗證。"),
                _ => format!("Wrote and verified {version} in the recovery partition."),
            };
            let y = widgets::list(c, t, f, y + gap, &[standing(l.pick(texts::skyward_update::SUCCEEDED), GREEN, Icon::Install, &detail)]).bottom;
            let restart = widgets::list(c, t, f, y + gap, &[Row::new(l.pick(texts::installed::REBOOT_TO_RECOVERY)).icon(ORANGE, Icon::Power)]);
            out.extend(hits(&restart.rows, &[Action::RebootTo(Target::Recovery)]));
            restart.bottom
        }
        job => {
            let mut y = y;
            match job.as_ref().and_then(|j| j.outcome.as_ref()) {
                Some(SkywardEnd::Stopped) => y = widgets::footnote(c, t, f, y, l.pick(texts::skyward_update::STOPPED)),
                Some(SkywardEnd::Download(why)) => y = widgets::footnote(c, t, f, y, &fmt::skyward_download_failure(l, why)),
                Some(SkywardEnd::NotWritten(why)) => {
                    y = widgets::footnote(c, t, f, y, l.pick(texts::skyward_update::NOT_WRITTEN));
                    y = widgets::footnote(c, t, f, y, why);
                }
                Some(SkywardEnd::WriteFailed(why)) => {
                    let warning = match l {
                        Lang::Hans => "Recovery 分区写入未完成。",
                        Lang::Hant => "Recovery 分割區寫入未完成。",
                        _ => "Writing the recovery partition did not finish.",
                    };
                    y = widgets::footnote(c, t, f, y, warning);
                    y = widgets::footnote(c, t, f, y, why);
                }
                Some(SkywardEnd::Updated) => unreachable!("an update that went in shows how it did"),
                None => {}
            }
            let mut row = Row::new(l.pick(texts::skyward_update::DOWNLOAD_AND_UPDATE));
            if !s.online() {
                row = row.subtitle(l.pick(texts::update::WLAN_FIRST));
            }
            let update = widgets::list(c, t, f, y + gap, &[row]);
            out.extend(hits(&update.rows, &[Action::UpdateSkyward]));
            update.bottom
        }
    }
}

fn wlan_needs_rom(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::WLAN_NEEDS_ROM_NOTE)
}

fn manage_wlan(lang: Lang) -> &'static str {
    lang.pick(crate::texts::ext::MANAGE_SAVED_WLAN)
}

fn wlan_scan_group(cx: &Ctx, canvas: &mut Canvas, out: &mut Vec<Hit>, y: f32, networks: &[(usize, &Network)]) -> f32 {
    if networks.is_empty() {
        return y;
    }
    let (theme, fonts) = (cx.t, cx.f);
    let tags: Vec<_> = networks.iter().map(|(_, network)| fmt::band_tag(network.bands)).collect();
    let rows: Vec<_> = networks.iter().zip(&tags).map(|((_, network), tag)| {
        let row = Row::new(&network.name).fan(fmt::signal_level(network.signal)).trail(Trail::Network {
            locked: !matches!(network.security, Security::Open | Security::Owe),
        });
        match tag {
            Some(tag) => row.tag(tag),
            None => row,
        }
    }).collect();
    let list = widgets::list(canvas, theme, fonts, y, &rows);
    let picks: Vec<_> = networks.iter().map(|(index, _)| Action::JoinNetwork(*index)).collect();
    out.extend(hits(&list.rows, &picks));
    for (rect, (index, _)) in list.rows.iter().zip(networks) {
        out.push(Hit { rect: widgets::round_button(theme, *rect), action: Action::NetworkDetails(*index) });
    }
    list.bottom
}

/// The WLAN switch; then the network chosen and how joining it goes, and
/// the networks in range, strongest first.
pub fn wlan(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let w = s.wlan.as_ref().expect("the WLAN page shows on a phone whose WLAN is brought up");
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    if s.wlan_needs_rom {
        let row = widgets::list(&mut c, t, f, top, &[Row::new(l.pick(texts::page::WLAN)).trail(Trail::None)]);
        let bottom = widgets::footnote(&mut c, t, f, row.bottom, wlan_needs_rom(l));
        let manage = widgets::list(&mut c, t, f, bottom + t.m.card_gap, &[Row::new(manage_wlan(l))]);
        out.extend(hits(&manage.rows, &[Action::Open(Screen::WlanSaved)]));
        return Frame::new(t, fit(c, t, manage.bottom), out, l.pick(texts::page::WLAN), top);
    }
    let on = !matches!(w.power, Power::Off | Power::Failed(_));
    let switch = widgets::list(&mut c, t, f, top, &[Row::new(l.pick(texts::page::WLAN)).trail(Trail::Switch(on))]);
    out.extend(hits(&switch.rows, &[Action::Toggle(Switch::Wlan)]));
    let mut y = switch.bottom;
    match &w.power {
        Power::Off => y = widgets::footnote(&mut c, t, f, y, l.pick(texts::wlan::TURN_ON_NOTE)),
        Power::Failed(why) => y = widgets::footnote(&mut c, t, f, y, &texts::wlan::cant_turn_on(l, why)),
        Power::Starting => y = widgets::footnote(&mut c, t, f, y, l.pick(texts::wlan::TURNING_ON_WLAN)),
        Power::On => {
            let locked = |s: Security| !matches!(s, Security::Open | Security::Owe);
            // The network chosen stands out in the accent, as the stock
            // page shows the one it is on.
            if let Some(j) = &w.joined {
                let found = w.networks.iter().find(|n| n.ssid == j.ssid);
                let (signal, bands) = match (&j.stage, found) {
                    (Joining::Connected(link), found) => (Some(link.signal), found.map_or(Bands::of(link.frequency), |n| n.bands)),
                    (_, Some(n)) => (Some(n.signal), n.bands),
                    (_, None) => (None, Bands::default()),
                };
                let tag = fmt::band_tag(bands);
                let mut row = Row::new(&j.name).fan(signal.map_or(0, fmt::signal_level)).subtitle(fmt::joining(l, &j.stage));
                row = row.trail(Trail::Network { locked: locked(j.security) });
                if let Some(tag) = &tag {
                    row = row.tag(tag);
                }
                let joined = widgets::list_toned(&mut c, t, f, y + t.m.card_gap, &[row], &Tone::lit(t));
                out.extend(hits(&joined.rows, &[Action::OpenJoined]));
                out.push(Hit { rect: widgets::round_button(t, joined.rows[0]), action: Action::OpenJoined });
                y = joined.bottom;
                if let Joining::Connected(link) = &j.stage
                    && let Some(note) = link.reach.as_ref().and_then(|r| fmt::reach(l, r))
                {
                    y = widgets::footnote(&mut c, t, f, y, &note);
                }
            }
            let (saved, others): (Vec<_>, Vec<_>) = w.networks.iter().enumerate()
                .filter(|(_, network)| w.joined.as_ref().is_none_or(|joined| joined.ssid != network.ssid))
                .partition(|(_, network)| s.saved_network(network).is_some());
            if !saved.is_empty() {
                y = widgets::section(&mut c, t, f, y, l.pick(crate::texts::ext::SAVED_WLAN_TITLE));
                y = wlan_scan_group(cx, &mut c, &mut out, y, &saved);
            }
            y = widgets::section(&mut c, t, f, y, l.pick(texts::wlan::NEARBY));
            if others.is_empty() && saved.is_empty() {
                y = widgets::footnote(&mut c, t, f, y - t.m.dp(10.0), l.pick(texts::wlan::LOOKING)) + t.m.card_gap;
            }
            y = wlan_scan_group(cx, &mut c, &mut out, y, &others);
            let list = widgets::list(&mut c, t, f, y + t.m.card_gap,
                &[Row::new(l.pick(texts::wlan::ADD_NETWORK)).tint(t.pal.accent).trail(Trail::None)]);
            out.extend(hits(&list.rows, &[Action::AddNetwork]));
            y = list.bottom;
        }
    }
    let manage = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(manage_wlan(l))]);
    out.extend(hits(&manage.rows, &[Action::Open(Screen::WlanSaved)]));
    let button = matches!(w.power, Power::On).then_some((widgets::Glyph::Refresh, Action::Rescan));
    Frame { button, ..Frame::new(t, fit(c, t, manage.bottom), out, l.pick(texts::page::WLAN), top) }
}

fn wlan_saved(cx: &Ctx) -> Frame {
    let (theme, fonts, state, lang) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut canvas = long_page(cx);
    let top = theme.m.content_top;
    let mut out = Vec::new();
    let bottom = if state.saved_wlan.is_empty() {
        widgets::footnote(&mut canvas, theme, fonts, top,
            lang.pick(crate::texts::ext::NO_SAVED_WLAN))
    } else {
        let mut networks: Vec<_> = state.saved_wlan.iter().enumerate().collect();
        networks.sort_by(|(_, left), (_, right)| left.ssid.cmp(&right.ssid));
        let names: Vec<_> = networks.iter().map(|(_, network)| String::from_utf8_lossy(&network.ssid)).collect();
        let subtitles: Vec<_> = networks.iter().map(|(_, network)| format!("{} · {}", fmt::security(lang, network.security),
            lang.pick(crate::texts::ext::TAP_TO_FORGET))).collect();
        let rows: Vec<_> = names.iter().zip(&subtitles).map(|(name, subtitle)| {
            Row::new(name.as_ref()).subtitle(subtitle)
                .trail(Trail::None)
        }).collect();
        let list = widgets::list(&mut canvas, theme, fonts, top, &rows);
        let actions: Vec<_> = networks.into_iter().map(|(index, _)| Action::ForgetSavedWlan(index)).collect();
        out.extend(hits(&list.rows, &actions));
        list.bottom
    };
    Frame::new(theme, fit(canvas, theme, bottom), out, manage_wlan(lang), top)
}

fn save_network(lang: Lang, on: bool) -> Row<'static> {
    Row::new(lang.pick(crate::texts::ext::SAVE_NETWORK)).trail(Trail::Switch(on))
}

fn password_options(cx: &Ctx, canvas: &mut Canvas, out: &mut Vec<Hit>, y: f32) {
    let state = cx.state;
    let rows = [Row::new(state.lang.pick(texts::wlan::SHOW_PASSWORD)).trail(Trail::Switch(state.show_password)),
        save_network(state.lang, state.save_network)];
    let list = widgets::list(canvas, cx.t, cx.f, y, &rows);
    out.extend(hits(&list.rows, &[Action::Toggle(Switch::ShowPassword), Action::ToggleSaveNetwork]));
}

/// The password of the network chosen: its name, what is typed, a switch
/// to show it, and the keyboard.
pub fn wlan_password(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let network = s.joining.as_ref().expect("the password page is for a network");
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, &network.name);
    let masked;
    let line = if s.show_password { &s.password } else { masked = s.password.masked(); &masked };
    let (y, caret, touch) = widgets::line_field(&mut c, t, f, y, line);
    password_options(cx, &mut c, &mut out, y + t.m.card_gap);
    keyboard_hits(&mut c, t, f, s, l.pick(texts::wlan::CONNECT), &mut out);
    Frame { caret: Some(caret), edit_lines: vec![(LineTarget::WlanPassword, touch)],
        ..Frame::new(t, c, out, l.pick(texts::wlan::ENTER_PASSWORD), top) }
}

/// A network added by hand: its name, how it is protected, its password
/// where it takes one with the switch that shows it, and the keyboard,
/// which types into the field touched. The protections open over the page
/// from their row, which alone then answers a touch.
pub fn wlan_add(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let m = &t.m;
    let a = s.adding.as_ref().expect("the page adds a network");
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::wlan::NETWORK_NAME));
    let (below, mut caret, touch) = widgets::line_field(&mut c, t, f, y, &a.name);
    out.push(Hit { rect: touch.rect, action: Action::TypeInto(Field::Name) });
    let mut edit_lines = vec![(LineTarget::WlanName, touch)];
    // Held down while its list is open, as the stock row stays.
    let tone = if a.choosing { Tone::page(&t.pressed()) } else { Tone::page(t) };
    let protection = [Row::new(l.pick(texts::wlan::SECURITY_TITLE)).trail(Trail::Choice(fmt::security(l, a.security)))];
    let security = widgets::list_toned(&mut c, t, f, below + m.card_gap, &protection, &tone);
    out.extend(hits(&security.rows, &[Action::ChooseSecurity]));
    if a.security.password() {
        let y = widgets::section(&mut c, t, f, security.bottom, l.pick(texts::wlan::PASSWORD));
        let masked;
        let line = if s.show_password { &s.password } else { masked = s.password.masked(); &masked };
        let (below, typed, touch) = widgets::line_field(&mut c, t, f, y, line);
        out.push(Hit { rect: touch.rect, action: Action::TypeInto(Field::Password) });
        edit_lines.push((LineTarget::WlanPassword, touch));
        if a.field == Field::Password {
            caret = typed;
        }
        password_options(cx, &mut c, &mut out, below + m.card_gap);
    }
    keyboard_hits(&mut c, t, f, s, l.pick(texts::wlan::CONNECT), &mut out);
    if !a.choosing {
        return Frame { caret: Some(caret), edit_lines, ..Frame::new(t, c, out, l.pick(texts::wlan::ADD_NETWORK), top) };
    }
    // A touch anywhere off the list closes it.
    out.clear();
    out.push(Hit { rect: Rect::new(0.0, 0.0, m.w as f32, m.h as f32), action: Action::CloseChoices });
    let names = ADDABLE.map(|p| fmt::security(l, p));
    let chosen = ADDABLE.iter().position(|&p| p == a.security);
    let held = ADDABLE.iter().position(|&p| s.held == Some(Action::PickSecurity(p)));
    let list = widgets::choices(&mut c, t, f, security.rows[0], &names, chosen, held);
    out.extend(hits(&list, &ADDABLE.map(Action::PickSecurity)));
    Frame::new(t, c, out, l.pick(texts::wlan::ADD_NETWORK), top)
}

/// A network's details, in the stock page's grid: for the one chosen, how
/// joining it goes and what it gave, and forgetting it; for any other, how
/// strong and how protected it is.
pub fn wlan_network(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let network = s.details.as_ref().expect("the details page is of a network");
    let joined = s.wlan.as_ref().and_then(|w| w.joined.as_ref()).filter(|j| j.ssid == network.ssid);
    let y = widgets::section_first(&mut c, t, f, top, &network.name);
    let detail = |icon, title, value: String| Detail { icon, title, value };
    let security = detail(Outline::Shield, l.pick(texts::wlan::SECURITY_TITLE), fmt::security(l, network.security).to_string());
    let signal = l.pick(texts::wlan::SIGNAL_STRENGTH);
    let title = l.pick(texts::wlan::DETAILS);
    let Some(j) = joined else {
        let items = [
            detail(Outline::Wifi, l.pick(texts::wlan::BANDS), fmt::bands(l, network.bands)),
            detail(Outline::Signal, signal, fmt::signal(l, network.signal).to_string()),
            security,
        ];
        let mut y = widgets::detail_grid(&mut c, t, f, y, &items);
        if network.security.password() {
            let save = widgets::list(&mut c, t, f, y + t.m.card_gap, &[save_network(l, s.saved_network(network).is_some())]);
            out.extend(hits(&save.rows, &[Action::ToggleSaveNetwork]));
            y = save.bottom;
        }
        return Frame::new(t, fit(c, t, y), out, title, top);
    };
    let mut items = vec![detail(Outline::Info, l.pick(texts::wlan::STATUS), fmt::joining(l, &j.stage).to_string())];
    match &j.stage {
        Joining::Connected(link) => {
            if let Some(n) = link.generation {
                items.push(detail(Outline::Wifi, l.pick(texts::wlan::STANDARD), fmt::generation(l, n)));
            }
            if let Some(speed) = link.speed {
                items.push(detail(Outline::Speed, l.pick(texts::wlan::LINK_SPEED), format!("{speed} Mbps")));
            }
            items.push(detail(Outline::Signal, signal, fmt::signal(l, link.signal).to_string()));
            items.push(security);
            items.push(detail(Outline::Address, l.pick(texts::wlan::IP_ADDRESS), link.address.to_string()));
            items.push(detail(Outline::Mask, l.pick(texts::wlan::SUBNET_MASK), link.mask.to_string()));
            if let Some(router) = link.router {
                items.push(detail(Outline::Router, l.pick(texts::wlan::ROUTER), router.to_string()));
            }
        }
        _ => {
            items.push(detail(Outline::Signal, signal, fmt::signal(l, network.signal).to_string()));
            items.push(security);
        }
    }
    let y = widgets::detail_grid(&mut c, t, f, y, &items);
    let mut rows = Vec::new();
    let mut actions = Vec::new();
    if network.security.password() {
        rows.push(save_network(l, s.saved_network(network).is_some()));
        actions.push(Action::ToggleSaveNetwork);
    }
    rows.push(Row::new(l.pick(texts::wlan::FORGET)).tint(t.pal.danger).trail(Trail::None));
    actions.push(Action::LeaveNetwork);
    let forget = widgets::list(&mut c, t, f, y + t.m.card_gap, &rows);
    out.extend(hits(&forget.rows, &actions));
    Frame::new(t, fit(c, t, forget.bottom), out, title, top)
}

fn file_location_name(lang: Lang, location: FileLocation) -> &'static str {
    match location {
        FileLocation::Storage => lang.pick(crate::texts::ext::INTERNAL_STORAGE),
        FileLocation::Usb => lang.pick(crate::texts::ext::USB_DRIVE),
        FileLocation::Root => lang.pick(crate::texts::ext::ROOT_DIR),
    }
}

pub fn media(cx: &Ctx) -> Frame {
    let (theme, fonts, lang) = (cx.t, cx.f, cx.state.lang);
    let mut canvas = page(cx);
    let mut controls = Vec::new();
    if let Some(view) = &cx.state.media {
        let margin = theme.m.margin;
        let center = theme.m.w as f32 / 2.0;
        canvas.text_center_in(&fonts.heading, &view.name, center, widgets::bar_bottom(theme) + theme.m.dp(20.0),
            theme.m.row_title_px, theme.pal.text, theme.m.w as f32 - 2.0 * margin);
        if let Some(audio) = &cx.state.audio {
            controls.extend(crate::app::audio::draw(&mut canvas, theme, fonts, lang, audio, view));
        } else if let Some(status) = &view.status {
            widgets::footnote(&mut canvas, theme, fonts, theme.m.h as f32 - theme.m.dp(108.0), status);
        } else if view.frame.is_none() {
            let loading = lang.pick(crate::texts::ext::OPENING);
            canvas.text_center(&fonts.heading, loading, center, theme.m.h as f32 / 2.0, theme.m.row_title_px, theme.pal.text);
        }
        if view.kind == crate::media::Kind::Image && view.frame.is_some() {
            use crate::media::Zoom;
            let width = theme.m.dp(60.0).min(theme.m.w as f32 / 4.0);
            let height = theme.m.dp(44.0);
            let top = theme.m.h as f32 - theme.m.dp(64.0);
            let labels = [(Zoom::Out, "−".to_owned()), (Zoom::Fit, format!("{}%", view.photo.percent())), (Zoom::In, "+".to_owned())];
            for (index, (zoom, label)) in labels.into_iter().enumerate() {
                let x = center + (index as f32 - 1.0) * (width + theme.m.dp(8.0));
                let rect = Rect::new(x - width * 0.5, top, width, height);
                let enabled = view.photo.can_zoom(zoom);
                canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, height * 0.5, theme.pal.text.with_alpha(20));
                canvas.text_center(&fonts.heading, &label, x, top + height * 0.5, theme.m.dp(16.0), theme.pal.text.with_alpha(if enabled { 255 } else { 120 }));
                if enabled { controls.push(Hit { rect, action: Action::MediaZoom(zoom) }); }
            }
        }
    }
    let button = (cx.state.picture_target.is_some() && cx.state.media.as_ref().is_some_and(|view| {
        view.kind == crate::media::Kind::Image && view.frame.is_some() && view.status.is_none()
    })).then_some((widgets::Glyph::Done, Action::ConfirmPicture));
    Frame { header: false, button, ..Frame::new(theme, canvas, controls, lang.pick(crate::texts::ext::MEDIA_VIEWER), theme.m.content_top) }
}

pub fn file_places(cx: &Ctx) -> Frame {
    let (theme, fonts, state) = (cx.t, cx.f, cx.state);
    let mut canvas = page(cx);
    let top = theme.m.content_top;
    let locations = [FileLocation::Storage, FileLocation::Usb, FileLocation::Root];
    let rows = [Icon::Folder, Icon::UsbDrive, Icon::Folder].into_iter().zip(locations).map(|(icon, location)| {
        Row::new(file_location_name(state.lang, location)).icon(BLUE, icon).subtitle(location.root())
    }).collect::<Vec<_>>();
    let card = widgets::list(&mut canvas, theme, fonts, top, &rows);
    let title = if state.picture_target.is_some() { texts::ext::PICTURE_CHOOSE } else { texts::page::FILES };
    Frame::new(theme, fit(canvas, theme, card.bottom), hits(&card.rows, &locations.map(Action::BrowseFiles)), state.lang.pick(title), top)
}

/// The file manager, every entry of the folder shown, folders first.
pub fn files(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    // An entry picked to copy or move goes to the folder shown, from the
    // bar held at the bottom.
    let file_controls = s.picture_target.is_none() && s.file_location.available(s);
    let dock = s.clip.as_ref().filter(|_| file_controls).map(|clip| {
        let go = l.pick(match clip.op {
            FileOp::Copy => texts::files::COPY_HERE,
            FileOp::Move => texts::files::MOVE_HERE,
        });
        let (canvas, rects) = widgets::dock_bar(t, f, files::overlay(t), &[l.pick(texts::common::CANCEL), go]);
        Dock { canvas, hits: hits(&rects, &[Action::Unpick, Action::Paste]) }
    });
    let button = file_controls.then_some((widgets::Glyph::More, Action::FileMenu));
    let root = if s.file_location == FileLocation::Root { l.pick(texts::files::ROOT) } else { file_location_name(l, s.file_location) };
    let path = if s.file_location == FileLocation::Root { s.files.path.as_str() } else {
        s.files.path.strip_prefix(s.file_location.root()).unwrap_or("").trim_start_matches('/')
    };
    let detail;
    let absent = match (s.file_location, &s.usb_drive) {
        (FileLocation::Usb, None) => Some((l.pick(texts::choose::NO_USB_DRIVE), l.pick(texts::choose::CONNECT_USB_DRIVE))),
        (FileLocation::Usb, Some(UsbDrive::Unreadable(why))) => {
            detail = texts::choose::usb_drive_format(l, why);
            Some((l.pick(texts::usb_drive::UNREADABLE), detail.as_str()))
        }
        _ => None,
    };
    Frame { dock, button, ..listing(cx, &s.files, root, path, absent, l.pick(texts::files::NONE), Action::OpenEntry, l.pick(texts::page::FILES)) }
}

fn file_menu(cx: &Ctx) -> Popup {
    let (state, lang) = (cx.state, cx.state.lang);
    let sorts = [
        (lang.among("文件名称", "檔案名稱", "File name"), FileSort::Name),
        (lang.among("文件大小", "檔案大小", "File size"), FileSort::Size),
        (lang.among("修改时间", "修改時間", "Date modified"), FileSort::Modified),
        (lang.among("文件类型", "檔案類型", "File type"), FileSort::Type),
    ].map(|(label, sort)| (label, Some(Action::SortFiles(sort)), state.file_sort == sort));
    let directions = [
        (lang.among("正序", "正序", "Ascending"), Some(Action::FileOrder(false)), !state.files_descending),
        (lang.among("倒序", "倒序", "Descending"), Some(Action::FileOrder(true)), state.files_descending),
    ];
    let mut commands = Vec::new();
    if state.can_create_folder() {
        commands.push((new_folder_title(lang), Some(Action::NewFolder), false));
    }
    commands.push((lang.pick(texts::page::TERMINAL), Some(Action::TerminalHere), false));
    let groups = [sorts.as_slice(), directions.as_slice(), commands.as_slice()];
    options_menu(cx, &groups, None, Action::CloseFileMenu)
}

type MenuItem<'a> = (&'a str, Option<Action>, bool);

fn options_menu(cx: &Ctx, groups: &[&[MenuItem<'_>]], title: Option<&str>, dismiss: Action) -> Popup {
    let (theme, fonts, state) = (cx.t, cx.f, cx.state);
    let (metrics, palette) = (&theme.m, &theme.pal);
    let button = widgets::button_rect(theme);
    let right = button.x - metrics.dp(4.0);
    let width = metrics.dp(if title.is_some() { 240.0 } else { 200.0 }).min(right - metrics.margin);
    let pad = metrics.dp(8.0);
    let gap = metrics.dp(16.0);
    let radius = metrics.dp(24.0);
    let title_height = if title.is_some() { metrics.dp(32.0) } else { 0.0 };
    let row_count = groups.iter().map(|group| group.len()).sum::<usize>();
    let spacing = pad * 2.0 + title_height + gap * (groups.len() - 1) as f32;
    let is_choice = dismiss == Action::CloseChoices;
    let anchor = is_choice.then_some(state.choice_anchor).flatten();
    let bottom = metrics.h as f32 - metrics.margin;
    let top = if is_choice { metrics.status_cy + metrics.status_px } else { button.y };
    let available = (bottom - top - spacing).max(0.0);
    let rows_that_fit = (available / metrics.dp(40.0)).floor() as usize;
    let visible = row_count.min(rows_that_fit.clamp(1, 8));
    let limit = row_count - visible;
    let items = || groups.iter().flat_map(|group| group.iter());
    let selected = items().position(|item| item.2 && item.1.is_some());
    let first = state.popup_first.unwrap_or_else(|| {
        selected.map_or(0, |index| index.saturating_add(1).saturating_sub(visible))
    }).min(limit);
    let row_height = if visible == 0 {
        0.0
    } else {
        metrics.dp(44.0).min(available / visible as f32)
    };
    let height = spacing + row_height * visible as f32;
    let shadow = metrics.dp(30.0).ceil();
    let inset = metrics.dp(20.0);
    let screen_width = metrics.w as f32;
    let card_x = anchor.map_or(right - width, |rect| {
        (rect.x + (rect.w - width) / 2.0).clamp(metrics.margin, screen_width - width - metrics.margin)
    });
    let default_y = if is_choice { (metrics.h as f32 - height) / 2.0 } else { button.y };
    let card_y = anchor.map_or(default_y, |rect| {
        let offset = metrics.dp(8.0);
        let below = rect.y + rect.h + offset;
        if below + height <= bottom { below } else { (rect.y - height - offset).max(top) }
    });
    let x = (card_x - shadow).round() as i32;
    let y = (card_y - shadow).round() as i32;
    let mut canvas = Canvas::new((width + 2.0 * shadow).ceil() as u32, (height + 2.0 * shadow).ceil() as u32);
    canvas.shadow_round_rect(shadow, shadow, width, height, radius, metrics.dp(8.0), palette.shadow);

    let mut hits = Vec::with_capacity(visible);
    let mut labels = Vec::with_capacity(visible);
    let mut separators = Vec::new();
    let rows_top = shadow + pad + title_height;
    let mut top = rows_top;
    let rows = groups.iter().enumerate().flat_map(|(group, rows)| rows.iter().map(move |item| (group, item)));
    let mut previous_group = None;
    for (group, &(label, action, selected)) in rows.skip(first).take(visible) {
        if previous_group.is_some_and(|previous| previous != group) {
            separators.push(top + gap / 2.0);
            top += gap;
        }
        previous_group = Some(group);
        labels.push((label, top + row_height / 2.0, selected, action.is_some()));
        if let Some(action) = action {
            hits.push(Hit { rect: Rect::new(shadow + x as f32, top + y as f32, width, row_height), action });
        }
        top += row_height;
    }
    let held = hits.iter().find(|hit| state.held == Some(hit.action)).map(|hit| hit.rect);
    canvas.fill_round_rect_graded(shadow, shadow, width, height, radius, &|at| {
        let screen_y = at + y as f32;
        if held.is_some_and(|row| screen_y >= row.y && screen_y < row.y + row.h) {
            over(palette.row_press, palette.popup)
        } else {
            palette.popup
        }
    });
    for at in separators {
        canvas.fill_rect(shadow + inset, at, width - 2.0 * inset, 1.0, palette.text.with_alpha(32));
    }
    if let Some(title) = title {
        let center = shadow + pad + title_height / 2.0;
        canvas.text_vc(&fonts.heading, title, shadow + inset, center, metrics.dp(14.0), palette.subtitle, Some(width - 2.0 * inset));
    }
    for (label, center, selected, enabled) in labels {
        let (size, ink, max_width) = if enabled {
            (16.0, if selected { palette.accent } else { palette.text }, width - metrics.dp(58.0))
        } else {
            (14.0, palette.subtitle, width - 2.0 * inset)
        };
        canvas.text_vc(&fonts.heading, label, shadow + inset, center, metrics.dp(size), ink, Some(max_width));
        if selected {
            widgets::tick(&mut canvas, theme, shadow + width - metrics.dp(30.0), center, palette.accent);
        }
    }
    let span = top - rows_top;
    if limit > 0 {
        let thumb = (span * visible as f32 / row_count as f32).max(metrics.dp(12.0)).min(span);
        let thumb_y = rows_top + (span - thumb) * first as f32 / limit as f32;
        let thumb_w = metrics.dp(2.0);
        canvas.fill_round_rect(shadow + width - pad, thumb_y, thumb_w, thumb, thumb_w / 2.0, palette.subtitle.with_alpha(128));
    }
    let scroll = PopupScroll {
        card: Rect::new(shadow + x as f32, shadow + y as f32, width, height),
        viewport: Rect::new(shadow + x as f32, rows_top + y as f32, width, span),
        pitch: row_height, first, visible, total: row_count,
    };
    let choices: Vec<_> = items().map(|item| item.1).collect();
    let selected = selected.and_then(|index| choices[index]);
    Popup { canvas, x, y, hits, dismiss, scroll, choices, selected }
}

/// A place's folders and the files in them that can be installed, to
/// choose one. A USB drive's page waits for one to be plugged in, and the
/// drive's files show as soon as it is.
pub fn choose(cx: &Ctx, place: Place) -> Frame {
    let (s, l) = (cx.state, cx.state.lang);
    let unreadable;
    let absent = match (place, &s.usb_drive) {
        (Place::UsbDrive, None) => Some((l.pick(texts::choose::NO_USB_DRIVE), l.pick(texts::choose::CONNECT_USB_DRIVE))),
        (Place::UsbDrive, Some(UsbDrive::Unreadable(why))) => {
            unreadable = texts::choose::usb_drive_format(l, why);
            Some((l.pick(texts::usb_drive::UNREADABLE), unreadable.as_str()))
        }
        _ => None,
    };
    let empty = l.pick(texts::choose::NONE);
    let folder = s.folder(Screen::Choose(place));
    listing(cx, folder, place_name(l, place), &folder.path, absent, empty, Action::ChooseEntry, l.pick(texts::choose::TITLE))
}

/// A folder laid out as the stock file manager lays one out: the path as
/// capsules from `top`, held under the bar once scrolled there, then the
/// entries in one list on the plain page, each row drawn as it scrolls into
/// view and touched for `action`. In place of the list, `absent` says why
/// nothing of the folder can be shown, and `empty` that it holds nothing.
fn listing(
    cx: &Ctx,
    folder: &Folder,
    top: &str,
    path: &str,
    absent: Option<(&str, &str)>,
    empty: &str,
    action: fn(usize) -> Action,
    title: &'static str,
) -> Frame {
    let (t, f) = (cx.t, cx.f);
    let bg = files::page(t);
    let mut c = sheet(cx, t.m.h, bg);
    let rows = match (absent, &folder.entries) {
        (Some((note, why)), _) => {
            files::note(&mut c, t, f, note, Some(why));
            None
        }
        (None, Err(why)) => {
            files::note(&mut c, t, f, cx.state.lang.pick(texts::files::UNREADABLE), Some(why));
            None
        }
        (None, Ok(entries)) if entries.is_empty() => {
            files::note(&mut c, t, f, empty, None);
            None
        }
        (None, Ok(entries)) => Some(files::rows(t, f, entries, action)),
    };
    let pinned = Some(files::strip(t, f, top, path));
    Frame { bg, rows, pinned, ..Frame::new(t, c, Vec::new(), title, t.m.dp(files::STRIP_TOP_DP)) }
}

/// Row `i` of the page's long list over the whole of `c`, sized for it,
/// drawn as the row comes into view.
pub fn row(screen: Screen, cx: &Ctx, i: usize, c: &mut Canvas) {
    match screen {
        Screen::Files | Screen::Choose(_) => {
            let folder = cx.state.folder(screen);
            let entries = folder.entries.as_ref().expect("a folder listed draws its rows");
            files::row(c, cx.t, cx.f, cx.state.lang, &entries[i], folder.listed, cx.state.zone());
        }
        Screen::Installing => widgets::output_row(c, cx.t, cx.f, &cx.state.script_output, i),
        Screen::MultiAndroidWork => widgets::output_row(c, cx.t, cx.f, &cx.state.multi_android.output, i),
        Screen::PartWork => {
            let work = cx.state.part_work.as_ref().expect("the page of partition work shows work");
            widgets::output_row(c, cx.t, cx.f, &work.output, i)
        }
        other => unreachable!("{other:?} draws no list row by row"),
    }
}

/// One entry of a folder, a file or a folder: what it is, and what can be
/// done with it. Deleting asks first, with a swipe.
pub fn file_info(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let e = s.file.as_ref().expect("the file page shows an entry");
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let folder = matches!(e.kind, FileKind::Folder { .. });
    let mut facts = vec![
        (l.pick(texts::files::NAME), e.name.clone()),
        (l.pick(texts::common::LOCATION), Path::new(&s.files.path).join(&e.name).to_string_lossy().into_owned()),
    ];
    let holds = l.pick(texts::files::HOLDS);
    match &e.kind {
        FileKind::Link { target, .. } => facts.push((l.pick(texts::files::POINTS_TO), target.clone())),
        FileKind::Folder { items: Some(n) } => facts.push((holds, texts::files::line::items(l, *n as u64))),
        FileKind::Folder { items: None } => facts.push((holds, l.pick(texts::common::UNREADABLE).to_string())),
        FileKind::File | FileKind::Special => facts.push((l.pick(texts::common::SIZE), texts::files::size(l, e.size, fmt::file_size(e.size)))),
    }
    facts.push((l.pick(texts::files::MODIFIED), fmt::datetime(l, e.modified, s.zone())));
    facts.push((l.pick(texts::files::PERMISSIONS), texts::files::owned_by(l, fmt::mode(e.mode), e.uid, e.gid)));
    let y = widgets::info_card(&mut c, t, f, top, &facts);
    let mut rows = Vec::new();
    let mut acts = Vec::new();
    // Images are flashed; packages and zips that install themselves are
    // installed.
    if installs(e) {
        let image = Path::new(&e.name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("img"));
        rows.push(Row::new(l.pick(if image { texts::files::FLASH } else { texts::page::INSTALL })));
        acts.push(Action::InstallEntry);
    }
    if e.kind == FileKind::File {
        rows.push(Row::new(l.pick(texts::files::EDIT)));
        acts.push(Action::EditEntry);
    }
    if s.file_location != FileLocation::Usb && let Some(action) = ArchiveAction::for_entry(e) {
        rows.push(Row::new(action.label(l)));
        acts.push(Action::ArchiveEntry(action));
    }
    rows.extend([Row::new(l.pick(texts::files::COPY)), Row::new(l.pick(texts::files::MOVE_TO)), Row::new(l.pick(texts::files::RENAME))]);
    acts.extend([Action::PickEntry(FileOp::Copy), Action::PickEntry(FileOp::Move), Action::RenameEntry]);
    // A link's own permissions mean nothing; its target is changed where
    // it is.
    if !matches!(e.kind, FileKind::Link { .. }) {
        rows.push(Row::new(l.pick(texts::files::CHANGE_PERMISSIONS)));
        acts.push(Action::OpenPermissions);
    }
    rows.push(Row::new(l.pick(texts::files::DELETE)).tint(t.pal.danger).trail(Trail::None));
    acts.push(Action::AskDelete);
    let actions = widgets::list(&mut c, t, f, y + t.m.card_gap, &rows);
    let mut out = hits(&actions.rows, &acts);
    let mut bottom = actions.bottom;
    if s.asking_delete {
        let what = match folder {
            true => texts::files::ask_delete_folder(l, &e.name),
            false => texts::files::ask_delete(l, &e.name),
        };
        let y = widgets::footnote(&mut c, t, f, actions.bottom, &what);
        let (label, danger) = confirm_label(Confirm::DeleteEntry, cx.state);
        let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
        out.push(Hit { rect: track, action: Action::Confirm(Confirm::DeleteEntry) });
        bottom = track.y + track.h;
    }
    let title = l.pick(if folder { texts::files::FOLDER_INFO } else { texts::files::FILE_INFO });
    Frame::new(t, fit(c, t, bottom), out, title, top)
}

/// The permission bits of the entry the file page shows, a switch each that
/// takes effect at once: reading, writing and running for its owner, its
/// group and everyone else, then the set-ID and sticky bits.
pub fn permissions(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let e = s.file.as_ref().expect("the permissions page shows an entry");
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let mode = e.mode & 0o7777;
    let bits = fmt::mode(e.mode);
    use texts::files::mode as said;
    let facts = [(l.pick(texts::files::NAME), e.name.clone()), (l.pick(texts::files::PERMISSIONS), said::bits(l, bits, format!("{mode:04o}")))];
    let mut y = widgets::info_card(&mut c, t, f, top, &facts);
    let mut out = Vec::new();
    let classes = [(said::OWNER, 6), (said::GROUP, 3), (said::OTHERS, 0)];
    let (read, write, run) = (l.pick(said::READ), l.pick(said::WRITE), l.pick(said::EXECUTE));
    let groups = classes.map(|(title, shift)| (l.pick(title), [(read, 4 << shift), (write, 2 << shift), (run, 1 << shift)]));
    let special = (l.pick(said::SPECIAL), [("SUID", 0o4000), ("SGID", 0o2000), (l.pick(said::STICKY), 0o1000)]);
    for (title, bits) in groups.into_iter().chain([special]) {
        y = widgets::section(&mut c, t, f, y, title);
        let rows = bits.map(|(name, bit)| Row::new(name).trail(Trail::Switch(mode & bit != 0)));
        let list = widgets::list(&mut c, t, f, y, &rows);
        out.extend(hits(&list.rows, &bits.map(|(_, bit)| Action::ModeBit(bit))));
        y = list.bottom;
    }
    Frame::new(t, fit(c, t, y), out, l.pick(texts::files::CHANGE_PERMISSIONS), top)
}

fn new_folder_title(lang: Lang) -> &'static str {
    lang.among("新建文件夹", "新增資料夾", "New folder")
}

fn entry_name(cx: &Ctx, creating: bool) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let (y, caret, touch) = widgets::line_field(&mut c, t, f, top, &s.new_name);
    let (title, note, done) = if creating {
        (new_folder_title(l), l.among("输入文件夹名称", "輸入資料夾名稱", "Enter a folder name"), l.among("创建", "建立", "Create"))
    } else {
        (l.pick(texts::files::RENAME), l.pick(texts::files::RENAME_NOTE), l.pick(texts::common::DONE))
    };
    widgets::footnote(&mut c, t, f, y, note);
    keyboard_hits(&mut c, t, f, s, done, &mut out);
    Frame { caret: Some(caret), edit_lines: vec![(LineTarget::Rename, touch)],
        ..Frame::new(t, c, out, title, top) }
}

/// The folder an entry goes to already holds its name: what to do.
pub fn clash(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let clash = s.clash.as_ref().expect("the clash page shows a clash");
    let (clip, into) = (&clash.clip, &clash.into);
    let name = Path::new(&clip.path).file_name().map_or_else(|| clip.path.clone(), |n| n.to_string_lossy().into_owned());
    use texts::files::clash as said;
    let skip = l.pick(match clip.op {
        FileOp::Copy => said::SKIP_COPY,
        FileOp::Move => said::SKIP_MOVE,
    });
    let mut c = page(cx);
    let top = t.m.content_top;
    let y = widgets::paragraph(&mut c, t, f, top, &said::there(l, into, name));
    // A folder can go into the folder of its name; replacing that one
    // takes all it holds with it, which the choice says.
    let (replace, merge) = match clash.folders {
        true => (said::REPLACE_FOLDER_NOTE, Some((Row::new(l.pick(said::MERGE)).subtitle(l.pick(said::MERGE_NOTE)), ClashChoice::Merge))),
        false => (said::REPLACE_NOTE, None),
    };
    let mut rows = Vec::new();
    let mut choices = Vec::new();
    if let Some((row, choice)) = merge {
        rows.push(row);
        choices.push(choice);
    }
    rows.extend([
        Row::new(l.pick(said::REPLACE)).subtitle(l.pick(replace)),
        Row::new(l.pick(said::SKIP)).subtitle(skip),
        Row::new(l.pick(said::KEEP_BOTH)).subtitle(l.pick(said::KEEP_BOTH_NOTE)),
    ]);
    choices.extend([ClashChoice::Replace, ClashChoice::Skip, ClashChoice::KeepBoth]);
    let list = widgets::list(&mut c, t, f, y + t.m.dp(12.0), &rows);
    let out = hits(&list.rows, &choices.into_iter().map(Action::Resolve).collect::<Vec<_>>());
    Frame::new(t, c, out, l.pick(said::TITLE), top)
}

/// Copying, moving or deleting: how far it has come and a way to stop it,
/// then, if it did not finish, why.
pub fn file_job(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let job = s.job.as_ref().expect("the job page shows work on files");
    let path = match &job.task {
        FileTask::Copy { path, .. } | FileTask::Move { path, .. } | FileTask::Delete { path }
        | FileTask::Archive { path, .. } => path,
    };
    use texts::files::job as said;
    let name = Path::new(path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
    let share = |(done, total): (u64, u64)| if total == 0 { 0.0 } else { done as f32 / total as f32 };
    // The bar stays while the work measures, so that the button under it
    // does not move. Deleting, and copying entries that hold no bytes, is
    // counted in entries.
    let (detail, done) = match (job.progress, &job.task) {
        (None, _) => (l.pick(texts::installing::GETTING_READY).to_string(), 0.0),
        (Some((bytes, _)), FileTask::Copy { .. }) if bytes.1 > 0 => (said::copied_of(l, fmt::file_size(bytes.0), fmt::file_size(bytes.1)), share(bytes)),
        (Some((bytes, _)), FileTask::Move { .. }) if bytes.1 > 0 => (said::moved_of(l, fmt::file_size(bytes.0), fmt::file_size(bytes.1)), share(bytes)),
        (Some((_, entries)), FileTask::Copy { .. }) => (said::copied_items(l, entries.0, entries.1), share(entries)),
        (Some((_, entries)), FileTask::Move { .. }) => (said::moved_items(l, entries.0, entries.1), share(entries)),
        (Some((_, entries)), FileTask::Delete { .. }) => (said::deleted_items(l, entries.0, entries.1), share(entries)),
        (Some((bytes, entries)), FileTask::Archive { action, .. }) => (
            format!("{} · {}", action.label(l), fmt::file_size(bytes.0)),
            if bytes.1 > 0 { share(bytes) } else { share(entries) },
        ),
    };
    let mut c = page(cx);
    let top = t.m.content_top;
    let y = widgets::progress_card(&mut c, t, f, top, &name, &detail, Some(done));
    let mut out = Vec::new();
    match &job.outcome {
        None => {
            let label = l.pick(if job.stopping { texts::common::STOPPING } else { texts::common::STOP });
            let stop = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(label).trail(Trail::None)]);
            if !job.stopping {
                out.extend(hits(&stop.rows, &[Action::StopJob]));
            }
        }
        Some(end) => {
            let why = match (end, &job.task) {
                (JobEnd::Stopped, FileTask::Copy { .. }) => l.pick(said::COPY_STOPPED).to_string(),
                (JobEnd::Stopped, FileTask::Move { .. }) => l.pick(said::MOVE_STOPPED).to_string(),
                (JobEnd::Stopped, FileTask::Delete { .. }) => l.pick(said::DELETE_STOPPED).to_string(),
                (JobEnd::Failed(why), FileTask::Copy { .. }) => said::copy_failed(l, why),
                (JobEnd::Failed(why), FileTask::Move { .. }) => said::move_failed(l, why),
                (JobEnd::Failed(why), FileTask::Delete { .. }) => said::delete_failed(l, why),
                (JobEnd::Stopped, FileTask::Archive { .. }) => l.pick(texts::common::STOPPED).to_string(),
                (JobEnd::Failed(why), FileTask::Archive { .. }) => why.clone(),
                (JobEnd::Done, _) => unreachable!("work done leaves its page"),
            };
            let y = widgets::footnote(&mut c, t, f, y, &why);
            let finish = widgets::list(&mut c, t, f, y + t.m.card_gap, &[Row::new(l.pick(texts::common::DONE)).trail(Trail::None)]);
            out.extend(hits(&finish.rows, &[Action::Back]));
        }
    }
    let title = match (&job.task, job.outcome.is_none()) {
        (FileTask::Archive { action, .. }, _) => action.label(l),
        (task, running) => l.pick(match (task, running) {
        (FileTask::Copy { .. }, true) => said::COPYING,
        (FileTask::Copy { .. }, false) => said::COPY_INCOMPLETE,
        (FileTask::Move { .. }, true) => said::MOVING,
        (FileTask::Move { .. }, false) => said::MOVE_INCOMPLETE,
        (FileTask::Delete { .. }, true) => said::DELETING,
        (FileTask::Delete { .. }, false) => said::DELETE_INCOMPLETE,
            (FileTask::Archive { .. }, _) => unreachable!(),
        }),
    };
    Frame { back: job.outcome.is_some(), ..Frame::new(t, c, out, title, top) }
}

/// A shell on a terminal: the screen it writes, the keys a phone keyboard
/// lacks, and the keyboard, every key of which goes to the shell.
pub fn terminal(cx: &Ctx) -> Frame {
    let (t, f, s) = (cx.t, cx.f, cx.state);
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    keyboard_hits(&mut c, t, f, s, s.lang.pick(texts::keyboard::ENTER), &mut out);
    let l = term::layout(t, f, top);
    term::draw(&mut c, t, f, &l, cx.term);
    let held = cx.term.is_some_and(|term| term.ctrl);
    let keys = term::keys(&mut c, t, f, &l, &term::TERM_KEYS, held);
    out.extend(keys.into_iter().map(|(rect, key)| Hit { rect, action: Action::TermKey(key) }));
    let button = cx.term.is_some_and(|term| term.running).then_some((widgets::Glyph::Close, Action::ForceCloseTerminal));
    Frame { scrollback: Some((l.card, l.pitch)), button, ..Frame::new(t, c, out, s.lang.pick(texts::page::TERMINAL), top) }
}

/// A text file being edited: where it is, its lines wrapped on a card, the
/// keys a phone keyboard lacks for moving the cursor, and the keyboard.
/// Once it is changed, the round button saves it.
pub fn editor(cx: &Ctx) -> Frame {
    let (t, f, s) = (cx.t, cx.f, cx.state);
    let ed = s.editor.as_ref().expect("the editor page shows a file");
    let mut c = page(cx);
    let mut out = Vec::new();
    keyboard_hits(&mut c, t, f, s, s.lang.pick(texts::keyboard::NEW_LINE), &mut out);
    editor::caption(&mut c, t, f, &ed.path);
    let l = editor::layout(t, f);
    let caret = editor::draw(&mut c, t, f, &l, ed);
    let keys = term::keys(&mut c, t, f, &l, &editor::EDITOR_KEYS, false);
    out.extend(keys.into_iter().map(|(rect, key)| Hit { rect, action: Action::TermKey(key) }));
    let button = ed.changed.then_some((widgets::Glyph::Done, Action::SaveText));
    let title = s.lang.pick(texts::files::EDIT);
    Frame { scrollback: Some((l.card, l.pitch)), caret, button, ..Frame::new(t, c, out, title, t.m.content_top) }
}

/// The time zone the status bar's clock and the times on the pages keep.
/// On a phone whose installed system's zone is known, a switch follows it
/// and tells which it is; a phone with no system, or one that has set no
/// zone, shows none. Under it a zone is chosen from a part of the world,
/// whose row names the zone kept while that is one of its own.
pub fn time_zone(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = match &s.system_zone {
        Some(zone) => {
            let name = listed(&zone.name).map_or(zone.name.as_str(), |at| l.pick(TIME_ZONES[at].name));
            let system = format!("{} · {name}", fmt::utc_offset(s.now, &zone.rules));
            let follow = Row::new(l.pick(texts::time_zone::FOLLOW_SYSTEM)).subtitle(&system).trail(Trail::Switch(s.follow_system_zone));
            let follow = widgets::list(&mut c, t, f, top, &[follow]);
            out.extend(hits(&follow.rows, &[Action::Toggle(Switch::SystemTimeZone)]));
            widgets::section(&mut c, t, f, follow.bottom, l.pick(texts::time_zone::CHOOSE))
        }
        None => top,
    };
    let kept = s.zone_listed();
    let rows = Region::ALL.map(|region| {
        let row = Row::new(l.pick(region.name()));
        match kept.filter(|&at| TIME_ZONES[at].region == Some(region)) {
            Some(at) => row.trail(Trail::Value(l.pick(TIME_ZONES[at].name))),
            None => row,
        }
    });
    let regions = widgets::list(&mut c, t, f, y, &rows);
    out.extend(hits(&regions.rows, &Region::ALL.map(|region| Action::OpenChoice(ChoiceMenu::TimeZone(region)))));
    let utc = listed(UTC).expect("UTC is a zone listed");
    let offset = fmt::utc_offset(s.now, fmt::rules(utc));
    let universal = Row::new(l.pick(TIME_ZONES[utc].name)).subtitle(&offset).trail(Trail::Check(kept == Some(utc)));
    let universal = widgets::list(&mut c, t, f, regions.bottom + t.m.card_gap, &[universal]);
    out.extend(hits(&universal.rows, &[Action::TimeZone(utc)]));
    let bottom = widgets::footnote(&mut c, t, f, universal.bottom, l.pick(texts::time_zone::NOTE));
    Frame::new(t, fit(c, t, bottom), out, l.pick(texts::page::TIME_ZONE), top)
}

/// Saving the logs, as a bug report asks for them.
pub fn logs(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::logs::CONTENTS));
    let parts = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::logs::RECOVERY_LOG)).subtitle(l.pick(texts::logs::RECOVERY_LOG_NOTE)).trail(Trail::Check(s.logs[0])),
        Row::new(l.pick(texts::logs::KERNEL_LOG)).subtitle(l.pick(texts::logs::KERNEL_LOG_NOTE)).trail(Trail::Check(s.logs[1])),
    ]);
    out.extend(hits(&parts.rows, &[Action::LogPart(0), Action::LogPart(1)]));
    let y = widgets::section(&mut c, t, f, parts.bottom, l.pick(texts::logs::SAVE_TO));
    let storage = l.pick(match cx.state.data.storage_open() {
        true => texts::logs::FOLDER,
        false => texts::decrypt::NEEDED,
    });
    let usb = l.pick(match s.usb_drive {
        Some(UsbDrive::Shown) => texts::logs::FOLDER,
        Some(UsbDrive::Unreadable(_)) => texts::usb_drive::UNREADABLE,
        None => texts::usb_drive::WANTED,
    });
    let places = widgets::list(&mut c, t, f, y, &[
        Row::new(l.pick(texts::logs::TEMPORARY)).subtitle(l.pick(texts::logs::TEMPORARY_NOTE)).trail(Trail::Check(s.logs_to == 0)),
        Row::new(place_name(l, Place::Storage)).subtitle(storage).trail(Trail::Check(s.logs_to == 1)),
        Row::new(place_name(l, Place::UsbDrive)).subtitle(usb).trail(Trail::Check(s.logs_to == 2)),
    ]);
    out.extend(hits(&places.rows, &[Action::LogsTo(0), Action::LogsTo(1), Action::LogsTo(2)]));
    let y = widgets::footnote(&mut c, t, f, places.bottom, l.pick(texts::logs::NOTE));
    let export = widgets::button(&mut c, t, f, y + t.m.dp(24.0), l.pick(texts::logs::EXPORT));
    out.push(Hit { rect: export, action: Action::ExportLogs });
    Frame::new(t, fit(c, t, export.y + export.h), out, l.pick(texts::page::LOGS), top)
}

/// The words the licence gives for a program's notice, which every
/// language but English reads its own rendering ahead of.
const LICENSE_ORIGINAL: &str = "Skyward\nCopyright (C) 2026 Kirk Lin\n\n\
This program is free software: you can redistribute it and/or modify it under the terms of the GNU Affero General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.\n\n\
This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero General Public License for more details.\n\n\
You should have received a copy of the GNU Affero General Public License along with this program. If not, see <https://www.gnu.org/licenses/>.";

/// Skyward's own licence.
pub fn license(cx: &Ctx) -> Frame {
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let y = widgets::info_card(&mut c, t, f, top, &[(l.pick(texts::license::TERMS_TITLE), l.pick(texts::license::TERMS).to_string())]);
    let bottom = match l.pick(texts::license::ORIGINAL_ALONE) {
        true => widgets::paragraph(&mut c, t, f, y + t.m.dp(4.0), LICENSE_ORIGINAL),
        false => {
            let y = widgets::paragraph(&mut c, t, f, y + t.m.dp(4.0), l.pick(texts::license::NOTICE));
            let y = widgets::section(&mut c, t, f, y, l.pick(texts::license::ORIGINAL));
            widgets::paragraph(&mut c, t, f, y - t.m.dp(16.0), LICENSE_ORIGINAL)
        }
    };
    Frame::new(t, fit(c, t, bottom), Vec::new(), l.pick(texts::page::LICENSE), top)
}

/// The monospaced typeface's licence, which names the copyright holders on
/// its first lines; the image carries the same file beside the font.
const MONO_LICENSE: &str = include_str!("../../../resources/fonts/KirkMono-OFL.txt");

/// The typefaces, as they name themselves, and the terms each is used under.
pub fn font_license(cx: &Ctx) -> Frame {
    let (t, f, l) = (cx.t, cx.f, cx.state.lang);
    let mut c = long_page(cx);
    let top = t.m.content_top;
    let (typeface, version, copyright) = (l.pick(texts::fonts::TYPEFACE), l.pick(texts::fonts::VERSION), l.pick(texts::fonts::COPYRIGHT));
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::fonts::INTERFACE_TEXT));
    let y = widgets::info_card(&mut c, t, f, y, &[
        (typeface, f.info.family.clone()),
        (version, f.info.version.clone()),
        (copyright, f.info.copyright.clone().expect("MiSans names its copyright holder")),
    ]);
    let y = widgets::paragraph(&mut c, t, f, y + t.m.dp(4.0), l.pick(texts::fonts::MISANS));
    let y = widgets::section(&mut c, t, f, y, l.pick(texts::fonts::TERMINAL_TEXT));
    let holders: Vec<&str> = MONO_LICENSE.lines().take_while(|l| l.starts_with("Copyright")).collect();
    let y = widgets::info_card(&mut c, t, f, y, &[
        (typeface, f.mono_info.family.clone()),
        (version, f.mono_info.version.clone()),
        (copyright, holders.join("\n")),
        (l.pick(texts::license::TERMS_TITLE), l.pick(texts::fonts::OFL).to_string()),
    ]);
    let bottom = widgets::paragraph(&mut c, t, f, y + t.m.dp(4.0), l.pick(texts::fonts::MONO));
    Frame::new(t, fit(c, t, bottom), Vec::new(), l.pick(texts::page::FONTS), top)
}

/// The phone's own fastbootd serving the computer: whether it runs, how far
/// the computer has the port, and where to go from here, chosen with the
/// keys and lit where they are.
pub fn fastboot(cx: &Ctx) -> Frame {
    let (t, f, s, i, l) = (cx.t, cx.f, cx.state, cx.info, cx.state.lang);
    let mut c = page(cx);
    let top = t.m.content_top;
    let running = l.pick(if s.fastboot.running { texts::fastboot::RUNNING } else { texts::fastboot::NOT_RUNNING });
    let link = l.pick(match s.fastboot.link {
        UsbLink::Connected => texts::fastboot::CONNECTED,
        UsbLink::Connecting => texts::fastboot::CONNECTING,
        UsbLink::Unplugged => texts::fastboot::NO_COMPUTER,
    });
    let facts = vec![
        Row::new("fastbootd").trail(Trail::Text(running)),
        Row::new("USB").trail(Trail::Text(link)),
        Row::new(l.pick(texts::specs::CODENAME)).trail(Trail::Text(&i.codename)),
    ];
    let y = widgets::section_first(&mut c, t, f, top, l.pick(texts::fastboot::STATUS));
    let state = widgets::list(&mut c, t, f, y, &facts);
    let y = widgets::footnote(&mut c, t, f, state.bottom, l.pick(texts::fastboot::NOTE));
    let y = widgets::section(&mut c, t, f, y, l.pick(texts::fastboot::LEAVE));
    let rows: Vec<Row> = FASTBOOT_CHOICES.iter().map(|&(title, _)| Row::new(l.pick(title)).trail(Trail::None)).collect();
    let choices = widgets::list(&mut c, t, f, y, &rows);
    let actions: Vec<Action> = FASTBOOT_CHOICES.iter().map(|&(_, action)| action).collect();
    let out = hits(&choices.rows, &actions);
    widgets::footnote(&mut c, t, f, choices.bottom, l.pick(texts::fastboot::KEYS));
    Frame { back: false, ..Frame::new(t, c, out, "Fastboot", top) }
}

/// Where to go once what the system asked for has stopped or cannot be
/// done, in the order the pages list them.
const AFTERWARDS: [(Text, Action); 3] = [
    (texts::installed::REBOOT_TO_SYSTEM, Action::RebootTo(Target::System)),
    (texts::afterwards::ENTER_RECOVERY, Action::Dismiss),
    (texts::reboot::target::POWER_OFF, Action::RebootTo(Target::PowerOff)),
];

/// The list of [`AFTERWARDS`] at `y`, and where it ends. Work the user
/// chose in the recovery goes back to its home page, rather than into it.
fn afterwards(c: &mut Canvas, t: &Theme, f: &Fonts, l: Lang, y: f32, asked: bool, out: &mut Vec<Hit>) -> f32 {
    let rows: Vec<Row> = AFTERWARDS
        .iter()
        .map(|&(title, action)| Row::new(l.pick(if action == Action::Dismiss && !asked { texts::afterwards::BACK_HOME } else { title })).trail(Trail::None))
        .collect();
    let choices = widgets::list(c, t, f, y, &rows);
    out.extend(hits(&choices.rows, &AFTERWARDS.map(|(_, action)| action)));
    choices.bottom
}

/// Erasing: each part and how far it has come, and once erasing has
/// stopped, why. What the system asked for leaves on its own once it is
/// done, and offers where to go only if it stops; what the user chose
/// offers where to go once it ends either way.
pub fn erase(cx: &Ctx) -> Frame {
    use std::cmp::Ordering;
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let e = &s.erase;
    let mut c = long_page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let failed = matches!(e.outcome, Some(Err(_)));
    // Only a part that went wrong was under way; whatever else stopped
    // erasing stopped it before any part began.
    let begun = !failed || matches!(e.outcome, Some(Err(EraseStop::Failed(..))));
    let heading = l.pick(match &e.outcome {
        None => texts::wipe::WIPING,
        Some(Ok(())) => texts::wipe::WIPED,
        Some(Err(_)) => texts::wipe::INCOMPLETE,
    });
    let mut y = widgets::section_first(&mut c, t, f, top, heading);
    if !e.parts.is_empty() {
        let states: Vec<String> = (0..e.parts.len())
            .map(|k| match (k.cmp(&e.done), failed) {
                (Ordering::Less, _) => l.pick(texts::wipe::WIPED).into(),
                (Ordering::Equal, false) => match e.progress {
                    Some((done, total)) if total > 0 => texts::wipe::wiping_share(l, percent(share(done, total))),
                    _ => l.pick(texts::wipe::WIPING).into(),
                },
                (Ordering::Equal, true) if begun => l.pick(texts::common::UNFINISHED).into(),
                (Ordering::Greater, false) => l.pick(texts::common::WAITING).into(),
                (Ordering::Equal | Ordering::Greater, true) => l.pick(texts::wipe::NOT_WIPED).into(),
            })
            .collect();
        let rows: Vec<Row> = e.parts.iter().zip(&states).map(|(&part, state)| Row::new(fmt::part(l, part)).trail(Trail::Text(state))).collect();
        y = widgets::list(&mut c, t, f, y, &rows).bottom;
    }
    let notes: Vec<String> = match (&e.outcome, e.asked, e.reset) {
        (Some(Err(stop)), _, _) => {
            let (what, detail) = fmt::erase_stop(l, stop);
            std::iter::once(what).chain(detail).collect()
        }
        (_, true, true) => {
            let leaving = match s.asked.shutdown_after {
                true => texts::erase::ALL_THEN_POWER_OFF,
                false => texts::erase::ALL_THEN_REBOOT,
            };
            vec![l.pick(leaving).into()]
        }
        (_, true, false) => vec![l.pick(if s.asked.shutdown_after { texts::parts::leaving::POWER_OFF } else { texts::parts::leaving::REBOOT }).into()],
        (None, false, _) => vec![l.pick(texts::wipe::KEEP_POWER).into()],
        (Some(Ok(())), false, true) if !e.data_reopenable => vec![l.pick(texts::erase::MADE_ANEW).into()],
        (Some(Ok(())), false, _) => Vec::new(),
    };
    for note in &notes {
        y = widgets::footnote(&mut c, t, f, y, note);
    }
    if let (true, Some(reason)) = (e.asked, &s.asked.reason) {
        y = widgets::info_card(&mut c, t, f, y + t.m.dp(12.0), &[(l.pick(texts::installing::REASON), reason.clone())]);
    }
    if failed || (!e.asked && e.outcome.is_some()) {
        let below = widgets::section(&mut c, t, f, y, l.pick(texts::common::ACTIONS));
        y = afterwards(&mut c, t, f, l, below, e.asked, &mut out);
    }
    let title = l.pick(match (e.reset, e.asked) {
        (true, _) => texts::wipe::RESET,
        (false, true) => texts::erase::WIPE_CACHE,
        (false, false) => texts::page::WIPE,
    });
    Frame { back: false, ..Frame::new(t, fit(c, t, y), out, title, top) }
}

/// The system could not start Android and asks whether to erase all user
/// data: start it again, look around the recovery first, or erase.
pub fn cant_start(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let mut y = widgets::paragraph(&mut c, t, f, top, l.pick(texts::cant_start::WHAT));
    if let Some(reason) = &s.asked.reason {
        y = widgets::info_card(&mut c, t, f, y + t.m.dp(12.0), &[(l.pick(texts::installing::REASON), reason.clone())]);
    }
    y = widgets::section(&mut c, t, f, y, l.pick(texts::common::ACTIONS));
    let rows = [
        Row::new(l.pick(texts::common::TRY_AGAIN)).subtitle(l.pick(texts::cant_start::STARTS_AGAIN)).trail(Trail::None),
        Row::new(l.pick(texts::afterwards::ENTER_RECOVERY)).subtitle(l.pick(texts::cant_start::WIPES_NOTHING)).trail(Trail::None),
    ];
    let choices = widgets::list(&mut c, t, f, y, &rows);
    out.extend(hits(&choices.rows, &[Action::RebootTo(Target::System), Action::Dismiss]));
    let y = widgets::footnote(&mut c, t, f, choices.bottom, l.pick(texts::cant_start::CANT_UNDO));
    let (label, danger) = confirm_label(Confirm::FactoryReset, cx.state);
    let track = widgets::confirm(&mut c, t, f, y + t.m.dp(24.0), label, danger, s.confirm);
    out.push(Hit { rect: track, action: Action::Confirm(Confirm::FactoryReset) });
    Frame { back: false, ..Frame::new(t, c, out, l.pick(texts::cant_start::TITLE), top) }
}

/// Something the system asked of the recovery that it does not do: what
/// was asked, and where to go instead.
pub fn unhandled(cx: &Ctx) -> Frame {
    let (t, f, s, l) = (cx.t, cx.f, cx.state, cx.state.lang);
    let mut c = page(cx);
    let mut out = Vec::new();
    let top = t.m.content_top;
    let mut items = vec![(l.pick(texts::unhandled::REQUEST), s.asked.unhandled.clone().unwrap_or_default())];
    if let Some(reason) = &s.asked.reason {
        items.push((l.pick(texts::installing::REASON), reason.clone()));
    }
    let y = widgets::info_card(&mut c, t, f, top, &items);
    let y = widgets::footnote(&mut c, t, f, y, l.pick(texts::unhandled::NOTE));
    let y = widgets::section(&mut c, t, f, y, l.pick(texts::common::ACTIONS));
    afterwards(&mut c, t, f, l, y, true, &mut out);
    Frame { back: false, ..Frame::new(t, c, out, l.pick(texts::unhandled::TITLE), top) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::BackupRefusal;

    #[test]
    fn reboot_selection_separates_name_from_note() {
        let fastboot = reboot_selection_row(Lang::Hans, 2);
        assert_eq!(fastboot.title, "重启到");
        assert_eq!(fastboot.sub, Some("用户空间 fastbootd"));
        assert!(matches!(fastboot.trail, Trail::Value("Fastboot")));

        let system = reboot_selection_row(Lang::Hans, 0);
        assert_eq!(system.sub, None);
        assert!(matches!(system.trail, Trail::Value("系统")));
    }

    #[test]
    fn the_mount_note_does_not_tell_standard_raphael_it_has_super() {
        let mut state = State { lang: Lang::En, raphael_layout: Some(false), ..State::default() };
        let standard = mount_description(&state);
        assert!(standard.contains("Static layout"));
        assert!(standard.contains("physical partitions"));
        assert!(!standard.contains("super"));
        state.raphael_layout = Some(true);
        state.raphael_retrofit = true;
        assert!(mount_description(&state).contains("Logical partitions"));
    }

    #[test]
    fn the_install_note_matches_raphael_layout_without_advertising_another_slot() {
        let mut state = State { lang: Lang::En, raphael_layout: Some(false), ..State::default() };
        let standard = install_description(&state);
        assert!(standard.contains("Static partitions"));
        assert!(standard.contains("full ROM or image"));
        assert!(standard.contains("manually"));
        assert!(!standard.contains("slot"));
        state.raphael_layout = Some(true);
        state.raphael_retrofit = true;
        assert_eq!(install_description(&state), Lang::En.pick(texts::install::WHAT_RAPHAEL_RETROFIT));
        state.raphael_layout = None;
        state.raphael_retrofit = false;
        assert_eq!(install_description(&state), standard);
    }

    fn job(restore: bool, checks: bool) -> BackupJob {
        let plan = vec![("boot".into(), 200), ("system".into(), 800)];
        BackupJob { restore, place: Place::Storage, checks, plan, at: None, outcome: None, stopping: false }
    }

    fn at(item: usize, done: u64, of: u64, checking: bool) -> BackupAt {
        BackupAt { item, done, of, checking }
    }

    #[test]
    fn a_script_shows_its_last_line_until_skyward_goes_back() {
        let said = ["- Flashing boot".to_string(), "  ".to_string()];
        let l = Lang::Hans;
        assert_eq!(script_stage(l, None, &[]), ("正在运行安装脚本", None));
        assert_eq!(script_stage(Lang::En, None, &[]), ("Running the install script", None));
        assert_eq!(script_stage(l, Some(&Stage::Script { thousandths: 250 }), &said), ("- Flashing boot", Some(0.25)), "past a blank line");
    }

    #[test]
    fn a_backup_checks_its_parts_last_and_a_restore_first() {
        // Halfway through writing system, 600 of the 1000 bytes: the first
        // of two passes, then the second.
        assert_eq!(job_progress(&job(false, true), &at(1, 400, 800, false)), (0.3, 600));
        assert_eq!(job_progress(&job(false, true), &at(1, 400, 800, true)), (0.8, 600));
        assert_eq!(job_progress(&job(false, false), &at(1, 400, 800, false)), (0.6, 600), "without a check, writing is all");
        assert_eq!(job_progress(&job(true, true), &at(0, 100, 200, true)), (0.05, 100));
        assert_eq!(job_progress(&job(true, true), &at(0, 100, 200, false)), (0.55, 100));
    }

    #[test]
    fn each_part_says_where_it_stands() {
        let states = |j: &BackupJob| (0..2).map(|k| part_state(Lang::Hans, j, k)).collect::<Vec<_>>();
        let mut b = job(false, true);
        assert_eq!(states(&b), ["等待中", "等待中"]);
        b.at = Some(at(1, 400, 800, false));
        assert_eq!(states(&b), ["已备份", "正在备份 50%"]);
        b.at = Some(at(0, 50, 200, true));
        assert_eq!(states(&b), ["正在校验 25%", "已备份"]);
        b.outcome = Some(BackupEnd::Failed("the backup does not hold what was stored".into()));
        assert_eq!(states(&b), ["未完成", "未校验"]);
        b.outcome = Some(BackupEnd::Saved("20261021-141639".into()));
        assert_eq!(states(&b), ["已校验", "已校验"]);
        let mut r = job(true, true);
        r.at = Some(at(1, 0, 800, true));
        assert_eq!(states(&r), ["已校验", "正在校验 0%"]);
        r.at = Some(at(0, 200, 400, false));
        assert_eq!(states(&r), ["正在恢复 50%", "已校验"]);
        r.outcome = Some(BackupEnd::Failed("write /dev/block/by-name/boot_b".into()));
        assert_eq!(states(&r), ["未完成", "未恢复"]);
        r.at = None;
        r.outcome = Some(BackupEnd::Refused(BackupRefusal::OlderAndroid { was: "17".into(), now: "16".into() }));
        assert_eq!(states(&r), ["未开始", "未开始"]);
    }

    #[test]
    fn each_part_says_where_it_stands_in_the_language() {
        let mut b = job(false, true);
        b.at = Some(at(1, 400, 800, false));
        assert_eq!((0..2).map(|k| part_state(Lang::En, &b, k)).collect::<Vec<_>>(), ["Backed up", "Backing up 50%"]);
        let mut r = job(true, true);
        r.at = Some(at(0, 200, 400, false));
        assert_eq!((0..2).map(|k| part_state(Lang::Hant, &r, k)).collect::<Vec<_>>(), ["正在還原 50%", "已驗證"]);
    }
}
