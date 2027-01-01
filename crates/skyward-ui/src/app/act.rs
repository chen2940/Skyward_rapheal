//! What a control does once it is tapped, typed on or swiped.

use super::*;

impl App {
    /// Carry out a tapped control.
    pub(super) fn act(&mut self, action: Action, now: u64) -> Vec<Effect> {
        let l = self.state.lang;
        match action {
            Action::Open(s) => {
                match s {
                    Screen::MultiAndroidSource if self.screen() != Screen::Install || !self.state.multi_android.supported => return Vec::new(),
                    Screen::MultiAndroidPlan | Screen::MultiAndroidWork | Screen::MultiAndroidLabel(_) => return Vec::new(),
                    Screen::MultiAndroidGroup(id) if self.screen() != Screen::BootSwitch
                        || !matches!(&self.state.multi_android.groups, Some(Ok(groups)) if groups.iter().any(|group| group.id == id)) =>
                    {
                        return Vec::new();
                    }
                    Screen::BootProfiles if self.screen() != Screen::BootSwitch || !self.state.multi_android.supported => return Vec::new(),
                    _ => {}
                }
                if (matches!(s, Screen::RootProvider(_)) && (self.screen() != Screen::Root || !self.state.root.android()))
                    || (s == Screen::RootModules && (self.screen() != Screen::Root || !self.state.raphael_boot_switch))
                    || s == Screen::RootModule
                    || (s == Screen::AeraSettings && !matches!(self.screen(), Screen::Settings | Screen::Tools))
                { return Vec::new(); }
                if s == Screen::Search && self.screen() == Screen::Home {
                    // The bar moves up from where it stands unfolded: a
                    // page easing there for the keys gets there at once.
                    if let Some((rest, _)) = self.seek.take() {
                        self.top_mut().1 = rest;
                    }
                    self.start_morph(true, now);
                    self.push(s);
                } else {
                    self.open(s);
                }
                return self.arrive_at(s);
            }
            Action::AutoPatchMenu | Action::CloseAutoPatchMenu => {
                if self.screen() == Screen::Install {
                    self.state.auto_patch_menu = action == Action::AutoPatchMenu
                        && !self.state.auto_patch_menu && self.state.can_select_auto_patch();
                    self.state.popup_first = None;
                    self.popup_focus = None;
                    self.refresh();
                }
            }
            Action::EditMultiAndroidLabel(target) => {
                let multi = &self.state.multi_android;
                let label = match (self.screen(), target) {
                    (Screen::MultiAndroidPlan, None) => Some(multi.options.label.clone()),
                    (Screen::MultiAndroidGroup(current), Some(id)) if current == id && multi.managed =>
                        multi.groups.as_ref().and_then(|groups| groups.as_ref().ok())
                            .and_then(|groups| groups.iter().find(|group| group.id == id)).map(|group| group.label.clone()),
                    _ => None,
                };
                if let Some(label) = label {
                    self.state.new_name = label.into();
                    self.state.layer = Layer::Letters;
                    self.open(Screen::MultiAndroidLabel(target));
                }
            }
            Action::ToggleMultiAndroidActivate => {
                if self.screen() == Screen::MultiAndroidPlan {
                    self.state.multi_android.options.activate ^= true;
                    self.refresh();
                }
            }
            Action::MultiAndroidCapacity(data_gib) => return self.plan_multi_android(data_gib),
            Action::MultiAndroidBacking(index, gib) => return self.choose_multi_android_backing(index, gib),
            Action::DropMultiAndroidFirmware => return self.decide_multi_android_firmware(false),
            Action::RestartMultiAndroid => {
                if self.screen() == Screen::MultiAndroidWork && self.state.multi_android.restart && !self.multi_android_firmware_pending() {
                    return vec![Effect::Reboot(Target::Recovery)];
                }
            }
            Action::ChooseMultiAndroidUpdate(id) => {
                let screen = self.screen();
                let multi = &mut self.state.multi_android;
                if screen == Screen::MultiAndroidGroup(id) && multi.managed
                    && matches!(&multi.groups, Some(Ok(groups)) if groups.iter().any(|group| group.id == id && !group.active && !group.primary))
                {
                    multi.update_target = Some(id);
                    self.open(Screen::MultiAndroidSource);
                }
            }
            Action::AutoPatchMagisk(enabled) => {
                let screen = self.screen();
                if (screen == Screen::Root || (screen == Screen::Install && self.state.auto_patch_menu))
                    && self.state.can_select_auto_patch()
                {
                    self.state.auto_patch_menu = false;
                    self.state.root.patch_after_install = enabled;
                    self.refresh();
                }
            }
            Action::ReadRoot => {
                if matches!(self.screen(), Screen::Root | Screen::RootProvider(_))
                    && self.state.raphael_boot_switch && !self.state.root.busy
                {
                    return vec![Effect::ReadRoot];
                }
            }
            Action::SyncRoot(provider) => {
                if self.screen() == Screen::RootProvider(provider) && self.state.can_sync_root() {
                    return vec![Effect::SyncRoot(provider)];
                }
            }
            Action::ReadRootModules => {
                if matches!(self.screen(), Screen::RootModules | Screen::RootModule)
                    && self.state.data.storage_open() && !self.state.root.busy
                {
                    return vec![Effect::ReadRootModules];
                }
            }
            Action::SelectRootModule(index) => {
                if self.screen() == Screen::RootModules && self.state.data.storage_open() && !self.state.root.busy
                    && let Some(module) = self.state.root.modules.as_ref().and_then(|modules| modules.get(index))
                {
                    self.state.root.selected_module = Some(module.id.clone());
                    self.open(Screen::RootModule);
                }
            }
            Action::SetRootModuleEnabled(_) | Action::CancelRootModuleRemoval => {
                if self.screen() == Screen::RootModule {
                    let action = match action {
                        Action::SetRootModuleEnabled(enabled) => ModuleAction::SetEnabled(enabled),
                        _ => ModuleAction::CancelRemoval,
                    };
                    if let Some(effect) = self.root_module_change(action) { return vec![effect]; }
                }
            }
            Action::OpenData => return self.open_data(),
            Action::Clock(action) => return self.clock_action(action, now),
            Action::ScanAera if self.screen() == Screen::Tools && self.state.allow_aera_plugins
                && self.state.data.storage_open() => return vec![Effect::ScanAera],
            Action::SelectAera(index) if self.screen() == Screen::Tools && self.state.allow_aera_plugins && self.state.data.storage_open()
                && self.state.aera_catalog.as_ref().and_then(|result| result.as_ref().ok())
                    .and_then(|catalog| catalog.plugins.get(index)).is_some_and(|entry| entry.launchable) => return vec![Effect::SelectAera(index)],
            Action::Aera(action) => return self.aera_action(action),
            Action::AeraButton(id) if self.screen() == Screen::Aera && self.state.allow_aera_plugins
                && self.state.data.storage_open() => return vec![Effect::AeraButton(id)],
            Action::ResetAeraFont if self.screen() == Screen::Tools && self.state.aera_font_selection.is_some() => {
                return vec![Effect::ResetAeraFont];
            }
            Action::Browser(BrowserAction::Close) if self.screen() == Screen::Aera => {
                if let Some(browser) = self.state.aera_browser.as_mut() {
                    browser.keyboard = false;
                    browser.manager = false;
                    return self.back(now);
                }
            }
            Action::Browser(action) => return self.aera_browser_action(action),
            Action::ScanAera | Action::SelectAera(_) | Action::AeraButton(_) | Action::ResetAeraFont => (),
            Action::BrowseFiles(location) => return self.browse_files(location),
            Action::BrowseGroupFiles(id) => {
                if let Screen::MultiAndroidGroup(current) = self.screen() && current == id
                    && let Some(group) = self.state.multi_android.groups.as_ref().and_then(|groups| groups.as_ref().ok())
                        .and_then(|groups| groups.iter().find(|group| group.id == id))
                {
                    return self.browse_group_files(group.primary, group.slot);
                }
            }
            Action::AudioToggle => return self.audio_toggle(),
            Action::AudioSkip(next) => return self.audio_skip(next),
            Action::MediaZoom(action) => {
                let viewport = crate::media::Photo::viewport(&self.theme());
                if self.screen() == Screen::Media && let Some(view) = &mut self.state.media
                    && view.kind == crate::media::Kind::Image && let Some(frame) = &view.frame
                {
                    view.photo.zoom(action, frame.size(), viewport);
                    self.refresh();
                }
            }
            Action::ToggleDataMount if self.screen() == Screen::Decrypt && self.state.data.can_toggle_mount() => {
                return if self.state.data.mounted() { vec![Effect::CloseData] } else { self.open_data() };
            }
            Action::ToggleDataMount => (),
            Action::Skip => {
                let left = self.screen();
                self.leave(true);
                if self.stack.len() > 1 {
                    self.stack.pop();
                } else {
                    *self.top_mut() = (Screen::Home, 0.0, Focus::Unset);
                }
                self.settle_page();
                self.refresh();
                if left == Screen::Decrypt && self.screen() == Screen::FilePlaces && self.state.data.storage_open() {
                    return self.browse_files(FileLocation::Storage);
                }
            }
            Action::Back | Action::CloseSearch => return self.back(now),
            Action::Theme { dark } => {
                if self.state.dark != dark {
                    self.state.dark = dark;
                    self.refresh();
                }
            }
            Action::SelectPicture(target) if self.screen() == Screen::Wallpaper => {
                self.open(Screen::FilePlaces);
                self.state.picture_target = Some(target);
            }
            Action::ConfirmPicture if self.screen() == Screen::Media => {
                if let Some(target) = self.state.picture_target
                    && let Some(view) = self.state.media.as_ref().filter(|view| view.kind == crate::media::Kind::Image && view.status.is_none())
                    && let Some(frame) = &view.frame
                {
                    let picture = crate::wallpaper::Wallpaper::from_frame(frame, (self.w, self.h));
                    return vec![Effect::SavePicture { target, picture: Some((view.name.clone(), picture)) }];
                }
            }
            Action::ResetPicture(target) if self.screen() == Screen::Wallpaper => {
                return vec![Effect::SavePicture { target, picture: None }];
            }
            Action::SelectPicture(_) | Action::ConfirmPicture | Action::ResetPicture(_) => (),
            // The switch moves at once; the runtime then tells how the WLAN
            // came up, or went off.
            Action::Toggle(Switch::Wlan) => {
                if self.state.wlan_needs_rom {
                    return Vec::new();
                }
                let w = self.state.wlan.as_mut().expect("the WLAN switch shows on a phone whose WLAN is brought up");
                let on = matches!(w.power, Power::Off | Power::Failed(_));
                *w = Wlan { power: if on { Power::Starting } else { Power::Off }, ..Wlan::default() };
                self.refresh();
                return vec![Effect::Wlan(on)];
            }
            // The zone the system's gave the clock stays as the one chosen,
            // where it is one the pages list.
            Action::Toggle(Switch::SystemTimeZone) => {
                if self.state.follow_system_zone
                    && let Some(at) = self.state.zone_listed()
                {
                    self.state.time_zone = at;
                }
                self.state.follow_system_zone.toggle();
                self.refresh();
            }
            Action::Toggle(Switch::FileTransfer) if !self.state.data.storage_open() => {}
            Action::Toggle(Switch::WifiTransfer) if !(self.state.data.storage_open() && self.state.wlan_ip().is_some()) => {}
            Action::Toggle(Switch::RememberCredential) => {
                self.state.remember_credential = !self.state.remember_credential;
                self.refresh();
            }
            Action::Toggle(Switch::AeraPlugins) => {
                if self.screen() == Screen::AeraSettings {
                    self.state.allow_aera_plugins = !self.state.allow_aera_plugins;
                    if !self.state.allow_aera_plugins {
                        self.state.allow_unofficial_aera_plugins = false;
                    }
                    self.state.aera_catalog = None;
                    self.refresh();
                }
            }
            Action::Toggle(Switch::UnofficialAeraPlugins) => {
                if self.screen() == Screen::AeraSettings && self.state.allow_aera_plugins {
                    self.state.allow_unofficial_aera_plugins = !self.state.allow_unofficial_aera_plugins;
                    self.state.aera_catalog = None;
                    self.refresh();
                }
            }
            Action::Toggle(switch) => {
                let on = match switch {
                    Switch::Vibrate => &mut self.state.vibrate,
                    Switch::FileTransfer => &mut self.state.file_transfer,
                    Switch::WifiTransfer => &mut self.state.wifi_transfer,
                    Switch::Compress => &mut self.state.compress,
                    Switch::ImageDirect => &mut self.state.image_direct,
                    Switch::Verify => &mut self.state.verify,
                    Switch::Signature => &mut self.state.check_signature,
                    Switch::VerifyInstall => &mut self.state.verify_install,
                    Switch::AllowLowBattery => &mut self.state.allow_low_battery,
                    Switch::PreventStockRecovery => &mut self.state.prevent_stock_recovery,
                    Switch::AutoDisableAvb => &mut self.state.auto_disable_avb,
                    Switch::ShowPassword => &mut self.state.show_password,
                    Switch::Wlan | Switch::SystemTimeZone | Switch::RememberCredential
                    | Switch::AeraPlugins | Switch::UnofficialAeraPlugins => unreachable!("the switch is turned above"),
                };
                *on = !*on;
                self.refresh();
            }
            Action::Calculator(key) => {
                self.state.calculator.press(key);
                self.refresh();
            }
            Action::MountToggle(i) => {
                if self.state.mount_failure.take().is_some() {
                    self.refresh();
                }
                let row = &self.state.mounts.as_ref().expect("a partition toggled is one the page lists")[i];
                let base = row.base.clone();
                if base == DATA_PARTITION {
                    self.open(Screen::Decrypt);
                    return Vec::new();
                }
                return vec![if row.mounted { Effect::Unmount(base) } else { Effect::Mount(base) }];
            }
            Action::RebootTarget(i) => {
                self.state.reboot = i;
                self.state.clear_choice_menu();
                self.refresh();
            }
            Action::BootTarget(target) => {
                if matches!(self.screen(), Screen::BootSwitch | Screen::BootProfiles) && self.state.raphael_boot_switch
                    && self.state.boot_catalog.profiles.get(target).is_some()
                {
                    self.state.boot_target = Some(target);
                    self.state.clear_choice_menu();
                    self.state.confirm = 0.0;
                    self.refresh();
                }
            }
            Action::LayoutTarget(target) => {
                if self.screen() == Screen::PartitionLayout && self.state.raphael_layout.is_some() {
                    self.state.layout_target = self.state.raphael_layout.filter(|&current| current != target).map(|_| target);
                    self.state.clear_choice_menu();
                    self.state.confirm = 0.0;
                    self.refresh();
                }
            }
            Action::OpenSettingChoice(menu) if self.screen() == Screen::Search => {
                self.open(Screen::Settings);
                return self.act(Action::OpenChoice(menu), now);
            }
            Action::OpenSettingChoice(_) => {}
            Action::OpenChoice(menu) => {
                if menu == ChoiceMenu::SkywardChannel && !self.state.can_change_skyward_channel() {
                    return Vec::new();
                }
                self.state.choice_menu = Some(menu);
                self.state.choice_menu_screen = Some(self.screen());
                self.state.popup_first = None;
                self.popup_focus = None;
                self.refresh();
            }
            Action::GptCapacity(choice) => {
                if self.screen() == Screen::GptRestore {
                    self.state.gpt_capacity = choice;
                    self.state.clear_choice_menu();
                    self.state.confirm = 0.0;
                    self.refresh();
                }
            }
            Action::LayoutSize(partition, bytes) => {
                if self.screen() == Screen::PartitionSizes
                    && let Some(sizes) = &self.state.layout_sizes
                    && let Some(mut target) = self.state.selected_layout_sizes()
                    && let Some(size) = target.get_mut(partition)
                {
                    *size = bytes;
                    if sizes.available.contains(&target) {
                        self.state.layout_size_target = (target != sizes.current).then_some(target);
                        self.state.clear_choice_menu();
                        self.state.confirm = 0.0;
                        self.refresh();
                    }
                }
            }
            // Everything takes in every part, so choosing it leaves the
            // parts out, and choosing a part on its own leaves it out.
            Action::WipeItem(item) => {
                if !self.state.wipe_choices(self.screen()).any(|choice| choice == item) {
                    return Vec::new();
                }
                let index = item.index();
                let on = !self.state.wipe[index];
                match (on, item) {
                    (true, Wipe::All) => {
                        self.state.wipe = [false; WIPES.len()];
                        self.state.wipe[index] = true;
                    }
                    (true, _) => {
                        self.state.wipe[Wipe::All.index()] = false;
                        self.state.wipe[index] = true;
                    }
                    (false, _) => self.state.wipe[index] = false,
                }
                self.refresh();
            }
            Action::PostInstallData | Action::PostInstallCache => {
                let cache = action == Action::PostInstallCache;
                if self.screen() == Screen::Installing && self.state.offers_post_install_wipe() && (!cache || self.state.cache_partition) {
                    let i = usize::from(cache);
                    self.state.post_install_wipe[i] = !self.state.post_install_wipe[i];
                    self.refresh();
                }
            }
            Action::Confirm(_) => self.say(l.pick(texts::toast::SLIDE_RIGHT), now),
            Action::Slider(_) | Action::Pattern => {}
            Action::Sideload => match self.state.install {
                Install::Idle | Install::Finished { .. } => {
                    self.begin_install(Install::Starting, Source::Computer, None);
                    if self.screen() == Screen::Installing {
                        self.refresh();
                    } else {
                        self.open(Screen::Installing);
                    }
                    return vec![Effect::Sideload];
                }
                _ => self.say(l.pick(INSTALL_UNFINISHED), now),
            },
            Action::FlashPartition(k) => {
                if let Install::Choosing(choice) = &mut self.state.install && k < choice.partitions.len() {
                    choice.partition = Some(k);
                    self.refresh();
                }
            }
            Action::RebootTo(target) => return vec![Effect::Reboot(target)],
            Action::EnterRecovery => return vec![Effect::EnterRecovery],
            Action::Dismiss => {
                self.stack = vec![(Screen::Home, 0.0, Focus::Unset)];
                self.settle_page();
                self.refresh();
                return vec![Effect::Dismiss];
            }
            Action::PickEntry(op) => {
                let path = self.entry_path();
                self.state.clip = Some(Clip { op, path });
                return self.back(now);
            }
            // A folder cannot go inside itself, and an entry moved to the
            // folder it is in stays put: the entry stays picked for another
            // folder.
            Action::Paste => {
                let clip = self.state.clip.clone().expect("only a picked entry is pasted");
                let (path, folder) = (std::path::Path::new(&clip.path), std::path::Path::new(&self.state.files.path));
                let name = path.file_name().map_or_else(|| clip.path.clone(), |n| n.to_string_lossy().into_owned());
                if folder.starts_with(path) {
                    self.say(&texts::toast::inside_itself(l, name), now);
                } else if clip.op == FileOp::Move && path.parent() == Some(folder) {
                    self.say(&texts::toast::already_there(l, name), now);
                } else {
                    return vec![Effect::Paste { op: clip.op, path: clip.path, into: self.state.files.path.clone(), clash: None }];
                }
            }
            Action::Unpick => {
                self.state.clip = None;
                self.refresh();
            }
            Action::FileMenu | Action::CloseFileMenu if self.screen() == Screen::Files => {
                self.state.file_menu = action == Action::FileMenu && !self.state.file_menu && self.state.file_location.available(&self.state);
                self.state.popup_first = None;
                self.popup_focus = None;
                self.refresh();
            }
            Action::SortFiles(sort) if self.screen() == Screen::Files && self.state.file_menu => {
                self.state.file_menu = false;
                self.order_files(sort, self.state.files_descending);
            }
            Action::FileOrder(descending) if self.screen() == Screen::Files && self.state.file_menu => {
                self.state.file_menu = false;
                self.order_files(self.state.file_sort, descending);
            }
            Action::NewFolder if self.screen() == Screen::Files && self.state.file_menu && self.state.can_create_folder() => {
                self.state.file_menu = false;
                self.state.new_name = Line::default();
                self.state.layer = Layer::Letters;
                self.open(Screen::CreateFolder);
            }
            Action::FileMenu | Action::CloseFileMenu | Action::SortFiles(_) | Action::FileOrder(_) | Action::NewFolder => {}
            Action::RenameEntry => {
                self.state.new_name = self.state.file.as_ref().expect("the file page shows an entry").name.clone().into();
                self.state.layer = Layer::Letters;
                self.open(Screen::Rename);
            }
            Action::EditEntry => return vec![Effect::OpenText(self.entry_path())],
            Action::InstallEntry => {
                let size = self.state.file.as_ref().expect("the file page shows an entry").size;
                return self.install_opened(self.entry_path(), size, now);
            }
            Action::SaveText => {
                let ed = self.state.editor.as_ref().expect("the editor page shows a file");
                return vec![Effect::SaveText { path: ed.path.clone(), text: ed.text() }];
            }
            Action::OpenPermissions => self.open(Screen::Permissions),
            Action::ModeBit(bit) => {
                let mode = self.state.file.as_ref().expect("the permissions page shows an entry").mode;
                return vec![Effect::SetMode { path: self.entry_path(), mode: (mode ^ bit) & 0o7777 }];
            }
            Action::ToggleTorch if self.screen() == Screen::Tools && self.state.raphael_layout.is_some() => {
                return vec![Effect::Torch(!self.state.torch_on)];
            }
            Action::ToggleTorch => {}
            Action::ArchiveEntry(action) => {
                if self.screen() == Screen::FileInfo && self.state.file_location != FileLocation::Usb
                    && self.state.file.as_ref().and_then(ArchiveAction::for_entry) == Some(action)
                {
                    return vec![Effect::Archive { path: self.entry_path(), action }];
                }
            }
            Action::AskDelete => {
                self.state.asking_delete = true;
                self.state.confirm = 0.0;
                self.refresh();
            }
            Action::Resolve(choice) => {
                let Clash { clip, into, .. } = self.state.clash.take().expect("a choice answers a clash");
                self.leave(true);
                self.stack.pop();
                self.settle_page();
                self.refresh();
                // Skipping the one entry picked leaves nothing to do.
                if choice == ClashChoice::Skip {
                    self.state.clip = None;
                    return Vec::new();
                }
                return vec![Effect::Paste { op: clip.op, path: clip.path, into, clash: Some(choice) }];
            }
            Action::StopJob => {
                let job = self.state.job.as_mut().expect("only work under way is stopped");
                if job.outcome.is_none() && !job.stopping {
                    job.stopping = true;
                    self.refresh();
                    return vec![Effect::StopJob];
                }
            }
            Action::StopRelabel => {
                let job = self.state.relabel.as_mut().expect("only work under way is stopped");
                if job.outcome.is_none() && !job.stopping {
                    job.stopping = true;
                    self.refresh();
                    return vec![Effect::StopRelabel];
                }
            }
            Action::OpenFilesystem(k) => {
                let from = self.screen();
                let Some(row) = self.state.filesystems.as_ref().and_then(|rows| rows.as_ref().ok())
                    .and_then(|rows| rows.get(k)) else { return Vec::new() };
                let (page, action) = match from {
                    Screen::OtherWipe if row.can_wipe() => (Screen::WipePartition, FsAction::Repair),
                    Screen::Filesystems if row.format_only() => (Screen::Filesystem, FsAction::Remake(row.others[0].clone())),
                    Screen::Filesystems => (Screen::Filesystem, FsAction::Repair),
                    _ => return Vec::new(),
                };
                self.state.fs_chosen = k;
                self.state.fs_action = action;
                self.open(page);
            }
            Action::ChooseFs(choice) => {
                let screen = self.screen();
                let Some(row) = self.fs_row().filter(|row| !row.inspect_only) else { return Vec::new() };
                let action = match choice {
                    FsChoice::Repair if screen == Screen::Filesystem && !row.format_only() => FsAction::Repair,
                    FsChoice::Remake(index) if matches!(screen, Screen::WipePartition | Screen::Filesystem) => {
                        let Some(filesystem) = row.others.get(index) else { return Vec::new() };
                        FsAction::Remake(filesystem.clone())
                    }
                    _ => return Vec::new(),
                };
                self.state.fs_action = action;
                self.refresh();
            }
            Action::ScreenOff(k) => {
                self.state.screen_off = k;
                self.state.clear_choice_menu();
                self.refresh();
            }
            Action::TimeZone(k) => {
                self.state.time_zone = k;
                self.state.follow_system_zone = false;
                self.state.clear_choice_menu();
                self.refresh();
            }
            Action::Language(l) => {
                self.state.lang = l;
                self.state.language_chosen = true;
                self.state.clear_choice_menu();
                self.refresh();
            }
            Action::ToggleBackupEncryption => self.state.encrypt_backup = !self.state.encrypt_backup,
            Action::BackupPart(SYSTEM_PART) if !self.state.system_backup_available => (),
            Action::BackupPart(MEDIA_PART) if self.state.raphael_staging => (),
            Action::BackupImage(index) => {
                if let Some((name, _, _)) = self.state.backup_images.get(index) {
                    if !self.state.backup_images_selected.remove(name) {
                        self.state.backup_images_selected.insert(name.clone());
                    }
                    self.refresh();
                }
            }
            Action::BackupPart(k) => {
                self.state.backup[k].toggle();
                self.refresh();
            }
            Action::BackupTo(place) => {
                self.state.backup_to = place;
                self.refresh();
            }
            // Preserve the ordinary group defaults, but require an explicit
            // selection before overwriting radio identity or calibration.
            Action::OpenBackup(i) => {
                let entry = self.state.backups[i].clone();
                let mut parts = entry.restorable_parts(&self.state);
                parts[EFS_PART] = false;
                self.state.restore = Some((entry, parts));
                self.state.restore_images.clear();
                self.state.asking_delete = false;
                self.open(Screen::RestoreBackup);
            }
            Action::RestorePart(k) => {
                let (_, parts) = self.state.restore.as_mut().expect("the restore page shows a backup");
                parts[k].toggle();
                self.state.restore_images.retain(|name| !skyward_backup::raphael_image_conflicts(name, parts[0], parts[SYSTEM_PART], parts[EFS_PART]));
                self.refresh();
            }
            Action::RestoreImage(index) => {
                let (entry, _) = self.state.restore.as_ref().expect("the restore page shows a backup");
                if let Some(name) = entry.restorable_images(&self.state).get(index).map(|name| (*name).to_owned()) {
                    if !self.state.restore_images.remove(&name) {
                        let (_, parts) = self.state.restore.as_mut().expect("the restore page shows a backup");
                        if skyward_backup::raphael_image_conflicts(&name, true, false, false) { parts[0] = false; }
                        if skyward_backup::raphael_image_conflicts(&name, false, true, false) { parts[SYSTEM_PART] = false; }
                        if skyward_backup::raphael_image_conflicts(&name, false, false, true) { parts[EFS_PART] = false; }
                        self.state.restore_images.insert(name);
                    }
                }
                self.refresh();
            }
            Action::StopBackup => {
                let job = self.state.backup_job.as_mut().expect("only work under way is stopped");
                if job.outcome.is_none() && !job.stopping {
                    job.stopping = true;
                    self.refresh();
                    return vec![Effect::StopBackup];
                }
            }
            Action::LogPart(k) => {
                self.state.logs[k].toggle();
                self.refresh();
            }
            Action::LogsTo(k) => {
                self.state.logs_to = k;
                self.refresh();
            }
            Action::ExportLogs if self.screen() == Screen::Installing && matches!(self.state.install, Install::ConfirmingScript { .. }) => {
                return vec![Effect::ExportLogs { recovery: true, kernel: true, place: self.state.install_log_destination() }];
            }
            Action::ExportLogs => {
                let [recovery, kernel] = self.state.logs;
                let place = match self.state.logs_to {
                    1 => Some(Place::Storage),
                    2 => Some(Place::UsbDrive),
                    _ => None,
                };
                let refused = match place {
                    _ if !recovery && !kernel => Some(texts::toast::CHOOSE_LOGS),
                    Some(Place::Storage) if !self.state.place_open(Place::Storage) => Some(DECRYPT_FIRST),
                    Some(Place::UsbDrive) if !self.state.place_open(Place::UsbDrive) => Some(match self.state.usb_drive {
                        Some(UsbDrive::Unreadable(_)) => USB_DRIVE_UNREADABLE,
                        _ => USB_DRIVE_WANTED,
                    }),
                    _ => None,
                };
                if let Some(why) = refused {
                    self.say(l.pick(why), now);
                } else {
                    return vec![Effect::ExportLogs { recovery, kernel, place }];
                }
            }
            Action::Type(cap) if self.screen() == Screen::Terminal => return self.term_typed(cap),
            Action::Type(cap) if self.screen() == Screen::Editor => self.edit_typed(cap),
            Action::Type(cap) => return self.type_key(cap, now),
            Action::TermKey(key) if self.screen() == Screen::Editor => {
                let ed = self.state.editor.as_mut().expect("the editor page shows a file");
                match key {
                    TermKey::Tab => ed.insert('\t'),
                    TermKey::Left => ed.left(),
                    TermKey::Up => ed.up(),
                    TermKey::Down => ed.down(),
                    TermKey::Right => ed.right(),
                    TermKey::Esc | TermKey::Ctrl => unreachable!("the editor's row has no {key:?}"),
                }
                self.edits += 1;
                self.refresh_text();
            }
            Action::TermKey(key) => {
                let Some(term) = self.term.as_mut() else { return Vec::new() };
                let bytes = term.key(key);
                let running = term.running;
                self.refresh();
                if running && !bytes.is_empty() {
                    return vec![Effect::TermInput(bytes)];
                }
            }
            Action::ForceCloseTerminal => {
                if self.screen() == Screen::Terminal && self.term.as_ref().is_some_and(|term| term.running) {
                    return vec![Effect::ForceCloseShell];
                }
            }
            Action::ClearSearch => {
                self.state.search.clear();
                self.edits += 1;
                self.refresh();
            }
            Action::OpenEntry(i) => {
                let entry = self.state.files.entry(i).clone();
                match entry.kind {
                    FileKind::Folder { .. } | FileKind::Link { folder: true, .. } => {
                        let scroll = self.top().1;
                        self.state.files.leave(scroll);
                        return vec![Effect::ReadDir(self.state.files.inside(&entry.name))];
                    }
                    FileKind::File if matches!(files::file_type(&entry.name), FileType::Text | FileType::Code) => {
                        return vec![Effect::OpenText(self.state.files.inside(&entry.name))];
                    }
                    FileKind::File if let Some(kind) = crate::media::Kind::from_name(&entry.name) => {
                        let path = self.state.files.inside(&entry.name);
                        self.start_media(entry, kind);
                        return vec![Effect::OpenMedia { path, kind }];
                    }
                    _ if installs(&entry) => {
                        let path = self.state.files.inside(&entry.name);
                        return self.install_opened(path, entry.size, now);
                    }
                    FileKind::File | FileKind::Link { folder: false, .. } | FileKind::Special => {
                        self.state.file = Some(entry);
                        self.open(Screen::FileInfo);
                    }
                }
            }
            // A shell already running goes to the folder; otherwise one starts
            // there.
            Action::TerminalHere => {
                self.state.file_menu = false;
                let folder = self.state.files.path.clone();
                let running = self.term.as_ref().is_some_and(|term| term.running);
                self.open(Screen::Terminal);
                self.state.layer = Layer::Letters;
                if running {
                    return vec![Effect::ShellTo(folder)];
                }
                self.shell_folder = folder.clone();
                return vec![Effect::StartShell(folder)];
            }
            Action::ChooseEntry(i) => {
                let screen = self.screen();
                let Screen::Choose(place) = screen else { unreachable!("only a place's folder is chosen in") };
                let folder = self.state.folder(screen);
                let entry = folder.entry(i).clone();
                let path = folder.inside(&entry.name);
                match entry.kind {
                    FileKind::Folder { .. } | FileKind::Link { folder: true, .. } => {
                        let scroll = self.top().1;
                        self.state.folder_mut(screen).leave(scroll);
                        return vec![Effect::ReadPlace(place, path)];
                    }
                    FileKind::File | FileKind::Link { folder: false, .. } => {
                        if self.stack.iter().rev().nth(1).is_some_and(|parent| parent.0 == Screen::MultiAndroidSource) {
                            self.choose_multi_android_package(place, path);
                            return Vec::new();
                        }
                        return self.install_file(place, path, entry.size, now);
                    }
                    FileKind::Special => unreachable!("a place lists no special files"),
                }
            }
            Action::OpenAncestor(depth) => {
                let screen = self.screen();
                let depth = if screen == Screen::Files { depth + self.state.file_location.depth() } else { depth };
                if let Some(path) = self.state.folder(screen).ancestor(depth) {
                    return vec![match screen {
                        Screen::Choose(place) => Effect::ReadPlace(place, path),
                        _ => Effect::ReadDir(path),
                    }];
                }
            }
            Action::JoinNetwork(i) => {
                let w = self.state.wlan.as_ref().expect("networks show on a phone whose WLAN is brought up");
                // A scan may have changed the list since the page was drawn.
                let Some(network) = w.networks.get(i).cloned() else { return Vec::new() };
                if w.joined.as_ref().is_some_and(|j| j.ssid == network.ssid) {
                    return self.act(Action::OpenJoined, now);
                }
                if let Some(saved) = self.state.saved_network(&network) {
                    return vec![Effect::JoinSavedWlan { saved: saved.clone(), security: network.security }];
                }
                match network.security {
                    Security::Wep => self.say(l.pick(texts::toast::WEP_UNSUPPORTED), now),
                    Security::Enterprise => self.say(l.pick(texts::toast::ENTERPRISE_UNSUPPORTED), now),
                    s if s.password() => self.ask_password(network),
                    _ => {
                        return vec![Effect::JoinWlan {
                            ssid: network.ssid,
                            name: network.name,
                            security: network.security,
                            password: Secret::default(),
                            save: false,
                        }]
                    }
                }
            }
            Action::NetworkDetails(i) => {
                let w = self.state.wlan.as_ref().expect("networks show on a phone whose WLAN is brought up");
                let Some(network) = w.networks.get(i).cloned() else { return Vec::new() };
                self.state.details = Some(network);
                self.open(Screen::WlanNetwork);
            }
            Action::OpenJoined => {
                let w = self.state.wlan.as_ref().expect("a network is chosen on a phone whose WLAN is brought up");
                let Some(j) = w.joined.clone() else { return Vec::new() };
                // As found, where it still is; as it was chosen otherwise.
                let found = w.networks.iter().find(|n| n.ssid == j.ssid).cloned();
                let network = found.unwrap_or(Network {
                    ssid: j.ssid,
                    name: j.name,
                    signal: 0,
                    frequency: 0,
                    bands: Default::default(),
                    security: j.security,
                });
                if j.stage == Joining::WrongPassword {
                    let save = self.state.saved_network(&network).is_some();
                    self.save_password_for(network, save);
                } else {
                    self.state.details = Some(network);
                    self.open(Screen::WlanNetwork);
                }
            }
            Action::LeaveNetwork => {
                let saved = self.state.details.as_ref().and_then(|network| self.state.saved_network(network)).cloned();
                let mut fx = self.back(now);
                if let Some(saved) = saved {
                    fx.push(Effect::SetWlanSaved { network: saved, save: false, disconnect: false });
                }
                fx.push(Effect::LeaveWlan);
                return fx;
            }
            Action::ForgetSavedWlan(index) => {
                if self.screen() == Screen::WlanSaved && let Some(network) = self.state.saved_wlan.get(index) {
                    return vec![Effect::SetWlanSaved { network: network.clone(), save: false, disconnect: true }];
                }
            }
            Action::ToggleSaveNetwork => match self.screen() {
                Screen::WlanPassword | Screen::WlanAdd => self.state.save_network = !self.state.save_network,
                Screen::WlanNetwork => {
                    let Some(network) = self.state.details.clone().filter(|network| network.security.password()) else { return Vec::new() };
                    if let Some(saved) = self.state.saved_network(&network) {
                        return vec![Effect::SetWlanSaved { network: saved.clone(), save: false, disconnect: false }];
                    }
                    let joined = self.state.wlan.as_ref().and_then(|wlan| wlan.joined.as_ref()).filter(|joined| {
                        joined.ssid == network.ssid && matches!(joined.stage, Joining::Addressing | Joining::Connected(_) | Joining::NoAddress(_))
                    });
                    if let Some(joined) = joined {
                        return vec![Effect::SetWlanSaved { network: SavedNetwork { ssid: joined.ssid.clone(), security: joined.security }, save: true, disconnect: false }];
                    }
                    self.save_password_for(network, true);
                }
                _ => (),
            },
            Action::Rescan => return vec![Effect::ScanWlan],
            Action::AddNetwork => {
                self.state.save_network = false;
                self.state.adding = Some(Adding { name: Line::default(), security: Security::Open, field: Field::Name, choosing: false });
                self.state.password.clear();
                self.state.show_password = false;
                self.state.layer = Layer::Letters;
                self.open(Screen::WlanAdd);
            }
            Action::TypeInto(field) => {
                let a = self.state.adding.as_mut().expect("the fields are on the page that adds a network");
                if a.field != field {
                    a.field = field;
                    self.refresh();
                }
            }
            Action::ChooseSecurity => {
                self.state.adding.as_mut().expect("the protection is on the page that adds a network").choosing = true;
                // The page draws the row held down while its list is open.
                self.row_press = None;
                self.row_art = None;
                self.refresh();
            }
            Action::PickSecurity(security) => {
                let a = self.state.adding.as_mut().expect("the protections open on the page that adds a network");
                a.security = security;
                a.choosing = false;
                // With no password to type, the keyboard types the name.
                if !security.password() {
                    a.field = Field::Name;
                }
                self.refresh();
            }
            Action::CloseChoices => {
                if let Some(adding) = self.state.adding.as_mut() {
                    adding.choosing = false;
                }
                self.state.clear_choice_menu();
                self.refresh();
            }
            // Asking takes a network, which the WLAN page joins.
            // The package goes to internal storage, which the decrypt page
            // opens, over a network the WLAN page joins.
            // Asking takes a network, which the WLAN page joins.
            Action::SkywardChannel(channel) => {
                if self.screen() == Screen::SkywardUpdate && self.state.can_change_skyward_channel() {
                    self.state.clear_choice_menu();
                    self.state.set_skyward_channel(channel);
                    self.refresh();
                }
            }
            Action::CheckSkyward => {
                if !self.state.can_change_skyward_channel() {
                    return Vec::new();
                }
                if !self.state.online() {
                    self.open(Screen::Wlan);
                    return self.arrive_at(Screen::Wlan);
                }
                self.state.clear_choice_menu();
                self.state.skyward_check = SkywardCheck::Asking;
                self.refresh();
                return vec![Effect::CheckSkyward];
            }
            // The build goes into the recovery partitions an install may
            // write too, so one waits for the other.
            Action::UpdateSkyward => {
                if !self.state.can_change_skyward_channel() {
                    return Vec::new();
                }
                let Some(build) = self.state.skyward_newest().filter(|release| release.newer).and_then(|release| release.build.clone()) else {
                    return Vec::new();
                };
                if !self.state.online() {
                    self.open(Screen::Wlan);
                    return self.arrive_at(Screen::Wlan);
                }
                if !matches!(self.state.install, Install::Idle | Install::Finished { .. }) {
                    self.say(l.pick(INSTALL_UNFINISHED), now);
                    return Vec::new();
                }
                self.state.clear_choice_menu();
                self.skyward_started();
                return vec![Effect::UpdateSkyward(build)];
            }
            // Only the download stops: writing, once begun, goes on to its
            // end.
            Action::StopSkywardUpdate => {
                let job = self.state.skyward_job.as_mut().expect("only an update under way is stopped");
                if job.outcome.is_none() && !job.stopping && !matches!(job.stage, Some(SkywardStage::Write { .. })) {
                    job.stopping = true;
                    self.refresh();
                    return vec![Effect::StopSkywardUpdate];
                }
            }
            Action::Unavailable(text) => self.say(text, now),
        }
        Vec::new()
    }

    /// The text the keyboard types into on this page.
    fn typing(&mut self) -> &mut String {
        match self.screen() {
            Screen::Decrypt => &mut self.state.code,
            Screen::BackupPassword | Screen::RestorePassword => self.state.backup_password.input(),
            s => panic!("{s:?} has no text field"),
        }
    }

    fn edit_key(&mut self, ch: Option<char>) {
        if let Some(target) = self.typing_line() {
            let line = self.line_mut(target).expect("the active field is shown");
            if let Some(ch) = ch { line.insert(ch); } else { line.backspace(); }
        } else if let Some(ch) = ch {
            self.typing().push(ch);
        } else {
            self.typing().pop();
        }
    }

    /// A key of the on-screen keyboard. A capital lasts one letter; return
    /// opens the first result of a search, and runs a terminal's command.
    fn type_key(&mut self, cap: Cap, now: u64) -> Vec<Effect> {
        if self.screen() == Screen::Aera && self.state.aera_browser.is_some() {
            return self.aera_browser_type(cap);
        }
        if self.screen() == Screen::Aera
            && self.state.aera.as_ref().is_some_and(|page| page.text_editor.is_some())
        {
            return self.aera_text_type(cap);
        }
        let (l, layer) = (self.state.lang, self.state.layer);
        if matches!(self.screen(), Screen::BackupPassword | Screen::RestorePassword)
            && self.state.backup_password.as_str().len() >= 128 && matches!(cap, Cap::Char(_) | Cap::Space)
        {
            return Vec::new();
        }
        match cap {
            Cap::Char(ch) => {
                let shifted = self.state.layer == Layer::Shifted;
                let ch = if shifted { ch.to_ascii_uppercase() } else { ch };
                self.edit_key(Some(ch));
                self.edits += 1;
                if shifted {
                    self.state.layer = Layer::Letters;
                }
            }
            Cap::Space => {
                self.edit_key(Some(' '));
                self.edits += 1;
            }
            Cap::Backspace => {
                self.edit_key(None);
                self.edits += 1;
            }
            Cap::Shift => {
                self.state.layer = if self.state.layer == Layer::Shifted { Layer::Letters } else { Layer::Shifted };
            }
            Cap::Show(layer) => self.state.layer = layer,
            Cap::Enter => match self.screen() {
                Screen::BackupPassword | Screen::RestorePassword => return self.enter_backup_password(now),
                Screen::Search => {
                    if let Some(first) = search::find_on(&self.state.search, l, |screen| self.state.offers(screen)).first() {
                        return self.act(first.action(), now);
                    }
                }
                Screen::Decrypt if self.state.code.is_empty() => self.say(l.pick(texts::toast::ENTER_LOCK), now),
                Screen::Decrypt => {
                    let code = std::mem::take(&mut self.state.code);
                    return self.unlock(code);
                }
                Screen::MultiAndroidLabel(target) => {
                    let label = self.state.new_name.as_str().trim().to_owned();
                    if label.chars().count() > 40 || label.chars().any(char::is_control) {
                        self.say(l.among("标签最多 40 个字符", "標籤最多 40 個字元", "Labels may contain up to 40 characters"), now);
                    } else if let Some(id) = target {
                        return vec![Effect::RenameMultiAndroid { id, label }];
                    } else {
                        self.state.multi_android.options.label = label;
                        return self.back(now);
                    }
                }
                // A name the folder cannot take is turned down here, in
                // the user's words; an unchanged one leaves the page.
                Screen::Rename | Screen::CreateFolder => {
                    let name = self.state.new_name.as_str().to_owned();
                    let creating = self.screen() == Screen::CreateFolder;
                    if creating && !self.state.can_create_folder() { return Vec::new(); }
                    let taken = self.state.files.entries.as_ref().is_ok_and(|entries| entries.iter().any(|e| e.name == name));
                    match name.as_str() {
                        "" => self.say(l.pick(texts::toast::ENTER_NAME), now),
                        "." | ".." => self.say(l.pick(texts::toast::NAME_DOTS), now),
                        _ if name.contains('/') => self.say(l.pick(texts::toast::NAME_SLASH), now),
                        _ if !creating && self.state.file.as_ref().is_some_and(|file| file.name == name) => return self.back(now),
                        _ if taken => self.say_taken(now),
                        _ if creating => return vec![Effect::CreateFolder { parent: self.state.files.path.clone(), name }],
                        _ => return vec![Effect::Rename { path: self.entry_path(), name }],
                    }
                }
                // A password the network's protection cannot take is turned
                // down here; one it can goes, and the WLAN page shows how
                // joining goes.
                Screen::WlanPassword => {
                    let network = self.state.joining.clone().expect("the password page is for a network");
                    match refused(l, network.security, &self.state.password) {
                        Some(why) => self.say(why, now),
                        None => {
                            let password = Secret(self.state.password.take());
                            let save = self.state.save_network;
                            let mut fx = self.back(now);
                            fx.push(Effect::JoinWlan { ssid: network.ssid, name: network.name, security: network.security, password, save });
                            return fx;
                        }
                    }
                }
                // So is a name no network can have; the keyboard then types
                // into the field turned down.
                Screen::WlanAdd => {
                    let a = self.state.adding.as_mut().expect("the page adds a network");
                    let (field, why) = match a.name.len() {
                        0 => (Field::Name, Some(l.pick(texts::toast::ENTER_NETWORK_NAME).to_string())),
                        n if n > SSID_MAX => (Field::Name, Some(texts::toast::network_name_long(l, SSID_MAX))),
                        _ if a.security.password() => (Field::Password, refused(l, a.security, &self.state.password).map(str::to_string)),
                        _ => (Field::Name, None),
                    };
                    match why {
                        Some(why) => {
                            if a.field != field {
                                a.field = field;
                                self.refresh();
                            }
                            self.say(&why, now)
                        }
                        None => {
                            let (name, security) = (a.name.as_str().to_owned(), a.security);
                            let password = match security.password() {
                                true => Secret(self.state.password.take()),
                                false => Secret::default(),
                            };
                            let save = security.password() && self.state.save_network;
                            let mut fx = self.back(now);
                            fx.push(Effect::JoinWlan { ssid: name.clone().into_bytes(), name, security, password, save });
                            return fx;
                        }
                    }
                }
                other => unreachable!("{other:?} shows no keyboard"),
            },
        }
        // What is typed shows above the keyboard, which stays as it was
        // while its keys do.
        if matches!(cap, Cap::Char(_) | Cap::Space | Cap::Backspace) && self.state.layer == layer {
            let t = self.theme();
            self.refresh_rows(0, (t.m.h as f32 - widgets::keyboard_height(&t)).floor() as u32);
        } else {
            self.refresh();
        }
        Vec::new()
    }

    fn root_module_change(&self, action: ModuleAction) -> Option<Effect> {
        let module = self.state.selected_root_module()?;
        self.state.can_change_root_module(module, action)
            .then(|| Effect::ChangeRootModule { id: module.id.clone(), action })
    }

    /// What a swipe-to-confirm control slid to its end does.
    pub(super) fn confirmed(&mut self, which: Confirm, now: u64) -> Vec<Effect> {
        self.confirmed_with_password(which, None, now)
    }

    fn enter_backup_password(&mut self, now: u64) -> Vec<Effect> {
        let saving = self.screen() == Screen::BackupPassword;
        let lang = self.state.lang;
        let password = std::mem::take(&mut self.state.backup_password);
        if password.as_str().trim().is_empty() || (saving && password.as_str().len() < 8) || password.as_str().len() > 128 {
            self.say(lang.pick(crate::texts::ext::PWD_INVALID), now);
            return Vec::new();
        }
        if saving {
            match self.state.backup_password_first.take() {
                None => {
                    self.state.backup_password_first = Some(password);
                    self.refresh();
                    return Vec::new();
                }
                Some(first) if first != password => {
                    self.say(lang.pick(crate::texts::ext::PWD_MISMATCH), now);
                    return Vec::new();
                }
                Some(_) => {}
            }
        }
        let mut effects = self.back(now);
        effects.extend(self.confirmed_with_password(if saving { Confirm::Backup } else { Confirm::Restore }, Some(password), now));
        effects
    }

    fn confirmed_with_password(&mut self, which: Confirm, password: Option<BackupPassword>, now: u64) -> Vec<Effect> {
        let (l, mut fx) = (self.state.lang, Vec::new());
        match which {
            Confirm::Reboot => fx.push(Effect::Reboot(TARGETS[self.state.reboot])),
            Confirm::PatchBoot | Confirm::RestoreBoot => {
                let restore = which == Confirm::RestoreBoot;
                if self.screen() == Screen::RootProvider(RootProvider::Magisk)
                    && if restore { self.state.can_restore_boot() } else { self.state.can_patch_boot() }
                {
                    fx.push(Effect::RootBoot { restore });
                }
            }
            Confirm::RemoveRootModule => {
                if self.screen() == Screen::RootModule
                    && let Some(effect) = self.root_module_change(ModuleAction::Remove)
                {
                    fx.push(effect);
                }
            }
            Confirm::BootSwitch => {
                if matches!(self.screen(), Screen::BootSwitch | Screen::BootProfiles) && self.state.raphael_boot_switch
                    && let Some(target) = self.state.boot_target.take()
                    && let Some(profile) = self.state.boot_catalog.profiles.get(target)
                {
                    fx.push(Effect::BootSwitch(profile.name.clone()));
                    self.refresh();
                }
            }
            Confirm::MultiAndroidInstall => {
                let multi = &self.state.multi_android;
                if self.screen() == Screen::MultiAndroidPlan && multi.update_target.is_none()
                    && matches!(multi.capacity, Some(Ok(_)))
                    && let (Some(package), Some(data_gib)) = (&multi.package, multi.data_gib)
                    && self.state.place_open(package.place)
                {
                    fx.push(Effect::InstallMultiAndroid { package: package.clone(), data_gib, options: multi.options.clone() });
                }
            }
            Confirm::MultiAndroidManage(delete) => {
                let multi = &self.state.multi_android;
                if let Screen::MultiAndroidGroup(id) = self.screen() && multi.managed
                    && matches!(&multi.groups, Some(Ok(groups)) if groups.iter().any(|group| group.id == id && !group.active
                        && if delete { !group.primary } else { group.ready }))
                {
                    fx.push(Effect::ManageMultiAndroid { id, delete });
                }
            }
            Confirm::MultiAndroidFirmware => fx.extend(self.decide_multi_android_firmware(true)),
            Confirm::MultiAndroidUpdate => {
                let multi = &self.state.multi_android;
                if self.screen() == Screen::MultiAndroidPlan && multi.managed
                    && let (Some(id), Some(package)) = (multi.update_target, &multi.package)
                {
                    fx.push(Effect::UpdateMultiAndroid { id, package: package.clone(), options: multi.options.clone() });
                }
            }
            Confirm::SwitchLayout => {
                if self.screen() == Screen::PartitionLayout && let Some(current) = self.state.raphael_layout {
                    let sizes = self.state.layout_size_target;
                    let resize = sizes.zip(self.state.layout_sizes.as_ref());
                    if sizes.is_some() && !resize.is_some_and(|(target, sizes)| sizes.available.contains(&target)) {
                        return fx;
                    }
                    let target = self.state.layout_target.take().unwrap_or(current);
                    if let Some((capacities, sizes)) = resize {
                        self.state.layout_size_target = None;
                        fx.push(Effect::ResizeLayout { dynamic: target, expected: sizes.current, target: capacities });
                    } else if target != current {
                        fx.push(Effect::SwitchLayout(target));
                    }
                    self.refresh();
                }
            }
            Confirm::RestoreGpt => {
                if self.screen() == Screen::GptRestore && let Some((bytes, capacity)) = self.state.gpt_restore_choice() {
                    fx.push(Effect::RestoreGpt { bytes, capacity });
                }
            }
            Confirm::Wipe => {
                let chosen: Vec<Wipe> = self.state.wipe_choices(self.screen())
                    .filter(|&item| self.state.wipe_selected(item)).collect();
                match chosen.is_empty() {
                    true => self.say(l.pick(texts::toast::CHOOSE_WIPE), now),
                    false => fx.push(Effect::Wipe(chosen)),
                }
            }
            Confirm::PostInstallWipe => {
                if self.screen() == Screen::Installing && self.state.offers_post_install_wipe() {
                    let [data, cache] = self.state.post_install_wipe;
                    let cache = cache && self.state.cache_partition;
                    if data || cache {
                        fx.push(Effect::PostInstallWipe { data, cache });
                    }
                }
            }
            Confirm::RunScript => {
                if matches!(self.state.install, Install::ConfirmingScript { .. }) {
                    self.state.install = Install::Scripting { stage: None, running: false };
                    fx.push(Effect::Install);
                    self.refresh();
                }
            }
            Confirm::Backup => {
                let s = &self.state;
                let refused = if !s.backup.contains(&true) && s.backup_images_selected.is_empty() {
                    Some(texts::toast::CHOOSE_BACKUP)
                } else if (s.backup[DATA_PART] || s.backup[MEDIA_PART]) && s.data != Data::Open {
                    Some(texts::toast::DECRYPT_TO_BACK_UP)
                } else if s.place_open(s.backup_to) {
                    None
                } else {
                    Some(match (s.backup_to, &s.usb_drive) {
                        (Place::Storage, _) if s.data == Data::Erased => DATA_ERASED,
                        (Place::Storage, _) => DECRYPT_FIRST,
                        (Place::UsbDrive, Some(UsbDrive::Unreadable(_))) => USB_DRIVE_UNREADABLE,
                        (Place::UsbDrive, _) => USB_DRIVE_WANTED,
                    })
                };
                if let Some(why) = refused {
                    self.say(l.pick(why), now);
                    return fx;
                }
                if s.encrypt_backup && password.is_none() {
                    self.state.layer = Layer::Letters;
                    self.open(Screen::BackupPassword);
                    return fx;
                }
                let verify = s.verify;
                let backup = if let Some(password) = password {
                    Effect::BackupProtected { parts: s.backup, images: s.backup_images_selected.iter().cloned().collect(),
                        place: s.backup_to, compress: s.compress, image_direct: s.image_direct, verify, password }
                } else if s.backup_images_selected.is_empty() {
                    Effect::Backup { parts: s.backup, place: s.backup_to, compress: s.compress, image_direct: s.image_direct, verify }
                } else {
                    Effect::BackupWithImages { parts: s.backup, images: s.backup_images_selected.iter().cloned().collect(),
                        place: s.backup_to, compress: s.compress, image_direct: s.image_direct, verify }
                };
                fx.push(backup);
            }
            Confirm::Restore => {
                let (entry, parts) = self.state.restore.as_ref().expect("the restore page shows a backup");
                let encrypted = entry.held.as_ref().is_ok_and(|held| held.encrypted);
                // The files of the data partition and of internal storage go
                // back into a data partition that is open: one erased is
                // made again by the system, as it next starts.
                let files = parts[DATA_PART] || parts[MEDIA_PART];
                let allowed = entry.restorable_parts(&self.state);
                let available = entry.restorable_images(&self.state);
                let images = &self.state.restore_images;
                if parts.iter().zip(allowed).any(|(&chosen, allowed)| chosen && !allowed)
                    || images.iter().any(|name| !available.contains(&name.as_str()) || skyward_backup::raphael_image_conflicts(name, parts[0], parts[SYSTEM_PART], parts[EFS_PART])) {
                    self.say(l.pick(texts::restore::STOCK_NOTE), now);
                } else if !parts.contains(&true) && images.is_empty() {
                    self.say(l.pick(texts::toast::CHOOSE_RESTORE), now);
                } else if files && self.state.data == Data::Erased {
                    self.say(l.pick(texts::toast::RESTORE_ONCE_MADE), now);
                } else if files && self.state.data != Data::Open {
                    self.say(l.pick(texts::toast::DECRYPT_TO_RESTORE), now);
                } else if encrypted && password.is_none() {
                    self.state.layer = Layer::Letters;
                    self.open(Screen::RestorePassword);
                } else if !images.is_empty() {
                    fx.push(Effect::RestoreWithImages { place: entry.place, name: entry.name.clone(), parts: *parts,
                        images: images.iter().cloned().collect(), password });
                } else if let Some(password) = password {
                    fx.push(Effect::RestoreProtected { place: entry.place, name: entry.name.clone(), parts: *parts, password });
                } else {
                    fx.push(Effect::Restore { place: entry.place, name: entry.name.clone(), parts: *parts });
                }
            }
            Confirm::DeleteBackup => {
                let (entry, _) = self.state.restore.as_ref().expect("the restore page shows a backup");
                fx.push(Effect::DeleteBackup { place: entry.place, name: entry.name.clone() });
            }
            Confirm::FactoryReset => fx.push(Effect::FactoryReset),
            Confirm::DeleteEntry => fx.push(Effect::Delete(self.entry_path())),
            Confirm::DisableAvb => {
                if self.screen() == Screen::Avb && matches!(&self.state.avb, Some(Ok(status)) if status.can_disable()) {
                    fx.push(Effect::DisableAvb);
                }
            }
            Confirm::RunRecoveryProtect => {
                if self.screen() == Screen::RecoveryProtect
                    && (self.state.prevent_stock_recovery || self.state.auto_disable_avb)
                {
                    fx.push(Effect::RunRecoveryProtect);
                }
            }
            Confirm::SetSelinux(enforcing) => {
                if self.screen() == Screen::Selinux && matches!(&self.state.selinux, Some(Ok(mode)) if *mode != enforcing) {
                    fx.push(Effect::SetSelinux(enforcing));
                }
            }
            // The partition has to be open; whether its users have unlocked
            // their own files makes no difference.
            Confirm::Relabel => match self.state.data {
                Data::Open | Data::Mounted | Data::Locked { .. } => fx.push(Effect::Relabel),
                Data::Opening => self.say(l.pick(DATA_OPENING), now),
                Data::Erased => self.say(l.pick(DATA_ERASED), now),
                Data::Closed | Data::Failed(_) => self.say(l.pick(texts::toast::OPEN_DATA_FIRST), now),
            },
            // The data partition is reached through its own key whether or
            // not it is open, but not while it is being opened or erased.
            Confirm::Filesystem => {
                let Some(row) = self.fs_row() else { return fx };
                if self.screen() == Screen::WipePartition
                    && !(row.can_wipe() && matches!(&self.state.fs_action, FsAction::Remake(fs) if row.others.contains(fs))) {
                    return fx;
                }
                if row.inspect_only { return fx; }
                let data = row.name == DATA_PARTITION;
                match (&self.state.fs_action, &self.state.data) {
                    (_, Data::Opening) if data => self.say(l.pick(DATA_OPENING), now),
                    (FsAction::Repair, Data::Erased) if data => self.say(l.pick(DATA_ERASED), now),
                    (action, _) => fx.push(Effect::Filesystem { name: row.name.clone(), action: action.clone() }),
                }
            }
            Confirm::Flash => {
                if let Install::Choosing(choice) = &self.state.install && let Some(partition) = choice.partition {
                    let name = choice.partitions[partition].name.clone();
                    fx.push(Effect::Flash { partition: name.clone() });
                    self.state.install = Install::Flashing { partition: name, stage: None };
                    self.refresh();
                }
            }
        }
        fx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn search_finds_by_pinyin_typed_on_its_own_keyboard() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Search, &f, &i);
        type_text(&mut app, &f, &i, "bf");
        assert_eq!(app.state.search, "bf");
        let opens: Vec<Action> = app.frame(&f, &i).hits.iter().map(|h| h.action).filter(|a| matches!(a, Action::Open(_))).collect();
        assert_eq!(opens, [Action::Open(Screen::Backup)]);
        tap(&mut app, &f, &i, Action::Type(Cap::Backspace));
        assert_eq!(app.state.search, "b");
        tap(&mut app, &f, &i, Action::ClearSearch);
        assert_eq!(app.state.search, "");
        type_text(&mut app, &f, &i, "xpsj");
        tap(&mut app, &f, &i, Action::Type(Cap::Enter));
        assert_eq!(app.screen(), Screen::Settings);
        assert_eq!(app.state.choice_menu, Some(ChoiceMenu::ScreenOff), "return opens the first result");
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::Settings);
        assert!(app.state.choice_menu.is_none());
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::Search);
    }

    #[test]
    fn touching_search_edits_the_middle_and_clear_still_clears() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Search, &f, &i);
        type_text(&mut app, &f, &i, "bxf");
        let theme = app.theme();
        let (rect, _) = widgets::search_layout(&theme);
        let frame = app.frame(&f, &i);
        let x = rect.x + theme.m.search_text_inset + frame.canvas.text_width(&f.heading, "bx", theme.m.row_title_px);
        app.touch(Touch::Down(x, rect.centre().1), &f, 0);
        app.touch(Touch::Up, &f, 0);
        tap(&mut app, &f, &i, Action::Type(Cap::Backspace));
        assert_eq!(app.state.search, "bf");
        tap(&mut app, &f, &i, Action::ClearSearch);
        assert!(app.state.search.is_empty());
        assert_eq!(app.state.search.caret(), 0);
    }

    #[test]
    fn shift_makes_one_capital_and_the_layers_switch() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Search, &f, &i);
        tap(&mut app, &f, &i, Action::Type(Cap::Shift));
        type_text(&mut app, &f, &i, "ab");
        assert_eq!(app.state.search, "Ab");
        tap(&mut app, &f, &i, Action::Type(Cap::Show(Layer::Digits)));
        type_text(&mut app, &f, &i, "1");
        tap(&mut app, &f, &i, Action::Type(Cap::Show(Layer::Symbols)));
        type_text(&mut app, &f, &i, "|");
        tap(&mut app, &f, &i, Action::Type(Cap::Space));
        assert_eq!(app.state.search, "Ab1| ");
        tap(&mut app, &f, &i, Action::Type(Cap::Show(Layer::Letters)));
        assert_eq!(app.state.layer, Layer::Letters);
    }

    #[test]
    fn a_key_shows_held_down_while_touched() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Search, &f, &i);
        let (x, y) = spot(&mut app, &f, &i, Action::Type(Cap::Char('q')));
        app.touch(Touch::Down(x, y), &f, 0);
        assert_eq!(app.state.key_held(), Some(Cap::Char('q')));
        app.touch(Touch::Up, &f, 0);
        assert_eq!(app.state.held, None);
        assert_eq!(app.state.search, "q");
    }
}
