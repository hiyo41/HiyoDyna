//! The GPUI Settings application: one window with the Island's settings
//! pages, bridged to the native Island thread.

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, TitleBar,
    button::{Button, ButtonVariants as _},
    group_box::GroupBoxVariant,
    h_flex,
    label::Label,
    setting::{
        NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, SettingSection,
        Settings as SettingsPanel, SettingsState,
    },
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement as _, KeyDownEvent, Keystroke, Modifiers, ParentElement as _, Render, SharedString,
    Styled as _, TaskExt as _, Window, WindowBounds, WindowOptions, div,
    prelude::FluentBuilder as _, px, size,
};

use super::{Snapshot, UiUpdate, command};
use crate::clock::ClockFormat;
use crate::hotkey::Shortcut;
use crate::i18n::{Language, tr};
use crate::settings::{
    AccentPreset, BouncePreset, DockAnchor, FrameRate, LyricsMode, MotionPreset,
    Settings as AppSettings, UpdateChannel,
};
use crate::tray::TrayCommand;

/// Starts the Settings application on the calling thread and opens its window.
pub(super) fn run(snapshot: Snapshot, receiver: smol::channel::Receiver<UiUpdate>) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            super::theme::install(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(860.0), px(700.0)), cx)),
                window_min_size: Some(size(px(520.0), px(480.0))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let receiver = receiver;
                cx.new(|cx| SettingsView::new(snapshot, receiver, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

/// What the shortcut capture row is telling the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CaptureFeedback {
    #[default]
    Idle,
    Prompt,
    Candidate,
    Unsupported,
    Applying,
    Updated,
    Error,
}

impl CaptureFeedback {
    fn text(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Prompt => tr("Press a shortcut with at least one modifier."),
            Self::Candidate => tr("Choose Apply to use this shortcut."),
            Self::Unsupported => tr("Use a modifier and a supported key."),
            Self::Applying => tr("Applying shortcut..."),
            Self::Updated => tr("Shortcut updated."),
            Self::Error => tr("This shortcut is unavailable. Your previous shortcut is unchanged."),
        }
    }

    fn is_error(self) -> bool {
        matches!(self, Self::Error | Self::Unsupported)
    }
}

#[derive(Default)]
struct Capture {
    active: bool,
    pending: Option<Shortcut>,
    feedback: CaptureFeedback,
}

struct SettingsView {
    snapshot: Snapshot,
    settings_state: Entity<SettingsState>,
    focus_handle: FocusHandle,
    capture: Capture,
    /// Whether the Custom frame-rate entry is selected in this window, so
    /// its number field is shown even before a non-preset value is typed.
    custom_frame_rate: bool,
    updates: crate::update::CheckSession,
}

impl SettingsView {
    fn new(
        snapshot: Snapshot,
        receiver: smol::channel::Receiver<UiUpdate>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        super::VISIBLE.store(true, Ordering::Release);
        let settings_state = cx.new(|cx| SettingsState::new(window, cx));
        let focus_handle = cx.focus_handle();
        let updates = crate::update::CheckSession::new(snapshot.settings.update);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(update) = receiver.recv().await {
                match update {
                    UiUpdate::Sync(snapshot) => {
                        if cx
                            .update(|_, cx| {
                                super::theme::apply_accent(snapshot.settings.accent, cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                        if this.update(cx, |view, cx| view.sync(snapshot, cx)).is_err() {
                            break;
                        }
                    }
                    UiUpdate::Focus => {
                        let _ = cx.update(|window, cx| {
                            cx.activate(true);
                            window.activate_window();
                        });
                    }
                    UiUpdate::ShortcutError => {
                        if this.update(cx, |view, cx| view.shortcut_error(cx)).is_err() {
                            break;
                        }
                    }
                    UiUpdate::HotkeyChord { modifiers, key } => {
                        if this
                            .update(cx, |view, cx| {
                                view.capture_candidate(Some(Shortcut { modifiers, key }), cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    UiUpdate::Quit => {
                        // Tear the window down before quitting: a window left
                        // alive until thread exit is destroyed during
                        // thread-local teardown, where its window procedure
                        // can no longer reach GPUI's executor.
                        let _ = cx.update(|window, cx| {
                            window.remove_window();
                            cx.quit();
                        });
                        break;
                    }
                }
            }
        })
        .detach();
        // Poll the manual update check without blocking the UI thread.
        cx.spawn_in(window, async move |this, cx| {
            let Ok(executor) = cx.update(|_, cx| cx.background_executor().clone()) else {
                return;
            };
            loop {
                executor.timer(Duration::from_millis(120)).await;
                let alive = this.update(cx, |view, cx| {
                    if view.updates.poll() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            snapshot,
            settings_state,
            focus_handle,
            capture: Capture::default(),
            custom_frame_rate: false,
            updates,
        }
    }

    /// Applies an authoritative snapshot from the Island.
    fn sync(&mut self, snapshot: Snapshot, cx: &mut Context<'_, Self>) {
        self.snapshot = snapshot;
        self.updates.set_channel(snapshot.settings.update);
        if self.capture.active
            && self.capture.feedback == CaptureFeedback::Applying
            && self.capture.pending == Some(snapshot.settings.shortcut)
        {
            self.capture.active = false;
            self.capture.pending = None;
            self.capture.feedback = CaptureFeedback::Updated;
            super::CAPTURING.store(false, Ordering::Release);
        }
        cx.notify();
    }

    fn begin_capture(&mut self) {
        self.capture.active = true;
        self.capture.pending = Some(self.snapshot.settings.shortcut);
        self.capture.feedback = CaptureFeedback::Prompt;
        super::CAPTURING.store(true, Ordering::Release);
    }

    fn cancel_capture(&mut self) {
        self.capture.active = false;
        self.capture.pending = None;
        self.capture.feedback = CaptureFeedback::Idle;
        super::CAPTURING.store(false, Ordering::Release);
    }

    fn capture_candidate(&mut self, candidate: Option<Shortcut>, cx: &mut Context<'_, Self>) {
        if !self.capture.active {
            return;
        }
        self.capture.pending = candidate.filter(|shortcut| is_capturable(*shortcut));
        self.capture.feedback = if self.capture.pending.is_some() {
            CaptureFeedback::Candidate
        } else {
            CaptureFeedback::Unsupported
        };
        cx.notify();
    }

    fn apply_capture(&mut self, cx: &mut Context<'_, Self>) {
        let Some(shortcut) = self.capture.pending else {
            return;
        };
        command(TrayCommand::Shortcut(shortcut));
        self.capture.feedback = CaptureFeedback::Applying;
        cx.notify();
    }

    fn shortcut_error(&mut self, cx: &mut Context<'_, Self>) {
        self.capture.active = false;
        self.capture.pending = None;
        self.capture.feedback = CaptureFeedback::Error;
        super::CAPTURING.store(false, Ordering::Release);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) {
        if !self.capture.active {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.cancel_capture();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Modifier-only presses arrive as ModifiersChanged; Tab and Enter keep
        // navigating the dialog instead of becoming the shortcut.
        if matches!(key, "tab" | "enter") {
            return;
        }
        self.capture_candidate(shortcut_from_keystroke(&event.keystroke), cx);
        cx.stop_propagation();
    }

    fn pages(&mut self, cx: &mut Context<'_, Self>) -> Vec<SettingPage> {
        let view = cx.entity();
        vec![
            appearance_page(
                &view,
                self.snapshot.settings.frame_rate,
                self.custom_frame_rate,
            ),
            motion_page(&view),
            clock_page(&view),
            music_page(&view),
            application_page(&view),
            about_page(),
        ]
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsView {
    fn render(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> impl gpui_kit::IntoElement {
        let pages = self.pages(cx);
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_key_down(event, cx);
            }))
            .child(
                TitleBar::new().child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(IconName::Settings2))
                        .child(Label::new(tr("HiyoDyna Settings"))),
                ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    SettingsPanel::new("hiyodyna-settings")
                        .state(&self.settings_state)
                        .with_group_variant(GroupBoxVariant::Outline)
                        .section(SettingSection::new(tr("Preferences")).pages(pages)),
                ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("restart")
                            .outline()
                            .label(tr("Restart"))
                            .on_click(|_, _, _| command(TrayCommand::Restart)),
                    )
                    .child(
                        Button::new("exit")
                            .danger()
                            .label(tr("Exit"))
                            .on_click(|_, _, _| command(TrayCommand::Exit)),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// Choice fields: one trait keeps each dropdown a single line.
// ---------------------------------------------------------------------------

trait Choice: Copy + 'static {
    const OPTIONS: &'static [(&'static str, &'static str)];
    fn key(self) -> &'static str;
    fn parse(key: &str) -> Option<Self>;
    fn command(self) -> TrayCommand;
    fn current(settings: &AppSettings) -> Self;
}

fn choice_item<T: Choice>(view: &Entity<SettingsView>, title: &'static str) -> SettingItem {
    let v = view.clone();
    let options = T::OPTIONS
        .iter()
        .map(|(key, label)| (SharedString::from(*key), SharedString::from(tr(label))))
        .collect::<Vec<_>>();
    SettingItem::new(
        tr(title),
        SettingField::dropdown(
            options,
            move |cx: &App| SharedString::from(T::current(&v.read(cx).snapshot.settings).key()),
            |value: SharedString, _cx: &mut App| {
                if let Some(choice) = T::parse(value.as_ref()) {
                    command(choice.command());
                }
            },
        ),
    )
}

fn bool_item(
    view: &Entity<SettingsView>,
    title: &'static str,
    get: fn(&Snapshot) -> bool,
    make: fn(bool) -> TrayCommand,
) -> SettingItem {
    let v = view.clone();
    SettingItem::new(
        tr(title),
        SettingField::switch(
            move |cx: &App| get(&v.read(cx).snapshot),
            move |value: bool, _cx: &mut App| command(make(value)),
        ),
    )
}

impl Choice for AccentPreset {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("ice", "Ice"), ("amber", "Amber"), ("mint", "Mint")];
    fn key(self) -> &'static str {
        match self {
            Self::Ice => "ice",
            Self::Amber => "amber",
            Self::Mint => "mint",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "ice" => Some(Self::Ice),
            "amber" => Some(Self::Amber),
            "mint" => Some(Self::Mint),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Accent(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.accent
    }
}

impl Choice for MotionPreset {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("slow", "Slow"), ("normal", "Normal"), ("fast", "Fast")];
    fn key(self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Normal => "normal",
            Self::Fast => "fast",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "slow" => Some(Self::Slow),
            "normal" => Some(Self::Normal),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Motion(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.motion
    }
}

impl Choice for BouncePreset {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("low", "Low"), ("medium", "Medium"), ("high", "High")];
    fn key(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Bounce(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.bounce
    }
}

impl Choice for ClockFormat {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("24", "24 hour"), ("12", "12 hour")];
    fn key(self) -> &'static str {
        match self {
            Self::TwentyFourHour => "24",
            Self::TwelveHour => "12",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "24" => Some(Self::TwentyFourHour),
            "12" => Some(Self::TwelveHour),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Clock(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.clock
    }
}

impl Choice for DockAnchor {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("left", "Left"), ("center", "Center"), ("right", "Right")];
    fn key(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "left" => Some(Self::Left),
            "center" => Some(Self::Center),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Dock(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.dock
    }
}

impl Choice for LyricsMode {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("auto", "Auto"), ("lines", "Lines"), ("words", "Words")];
    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Lines => "lines",
            Self::Words => "words",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "auto" => Some(Self::Auto),
            "lines" => Some(Self::Lines),
            "words" => Some(Self::Words),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Lyrics(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.lyrics
    }
}

impl Choice for UpdateChannel {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("build", "Build"), ("stable", "Stable")];
    fn key(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Stable => "stable",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "build" => Some(Self::Build),
            "stable" => Some(Self::Stable),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Update(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.update
    }
}

impl Choice for Language {
    const OPTIONS: &'static [(&'static str, &'static str)] = &[
        ("system", "System"),
        ("en", "English"),
        ("vi", "Tiếng Việt"),
    ];
    fn key(self) -> &'static str {
        self.as_str()
    }
    fn parse(key: &str) -> Option<Self> {
        Self::parse(key)
    }
    fn command(self) -> TrayCommand {
        TrayCommand::Language(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.language
    }
}

impl Choice for f32 {
    const OPTIONS: &'static [(&'static str, &'static str)] =
        &[("0", "0 px"), ("8", "8 px"), ("16", "16 px")];
    fn key(self) -> &'static str {
        match self as i32 {
            8 => "8",
            16 => "16",
            _ => "0",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        match key {
            "0" => Some(0.0),
            "8" => Some(8.0),
            "16" => Some(16.0),
            _ => None,
        }
    }
    fn command(self) -> TrayCommand {
        TrayCommand::TopGap(self)
    }
    fn current(settings: &AppSettings) -> Self {
        settings.top_gap
    }
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

fn appearance_page(
    view: &Entity<SettingsView>,
    frame_rate: FrameRate,
    custom_editing: bool,
) -> SettingPage {
    let mut items = vec![
        choice_item::<AccentPreset>(view, "Accent"),
        bool_item(
            view,
            "Soft shadow",
            |snapshot| snapshot.settings.shadow,
            TrayCommand::Shadow,
        ),
    ];
    items.extend(frame_rate_items(view, frame_rate, custom_editing));
    SettingPage::new(tr("Appearance"))
        .icon(Icon::new(IconName::Palette))
        .default_open(true)
        .group(SettingGroup::new().items(items))
}

/// Presets plus a Custom entry. The exact number field exists only while
/// Custom is selected (or a non-preset value is active), so an unchosen
/// custom rate is neither shown nor editable.
fn frame_rate_items(
    view: &Entity<SettingsView>,
    current: FrameRate,
    custom_editing: bool,
) -> Vec<SettingItem> {
    let custom_value = match current {
        FrameRate::Fixed(fps) if !FrameRate::PRESETS.contains(&fps) => Some(fps),
        _ => None,
    };
    let custom_shown = custom_editing || custom_value.is_some();
    let mut options: Vec<(SharedString, SharedString)> =
        [("display", "Match display"), ("unlimited", "Unlimited")]
            .into_iter()
            .map(|(key, label)| (SharedString::from(key), SharedString::from(tr(label))))
            .collect();
    for fps in FrameRate::PRESETS.into_iter().chain(custom_value) {
        options.push((
            SharedString::from(fps.to_string()),
            SharedString::from(format!("{fps} fps")),
        ));
    }
    options.push((
        SharedString::from("custom"),
        SharedString::from(tr("Custom…")),
    ));

    let v = view.clone();
    let rate = SettingItem::new(
        tr("Frame rate"),
        SettingField::dropdown(
            options,
            move |cx: &App| {
                let view = v.read(cx);
                let rate = view.snapshot.settings.frame_rate;
                if view.custom_frame_rate
                    || matches!(rate, FrameRate::Fixed(fps) if !FrameRate::PRESETS.contains(&fps))
                {
                    return SharedString::from(tr("Custom…"));
                }
                SharedString::from(match rate {
                    FrameRate::Display => tr("Match display").to_string(),
                    FrameRate::Unlimited => tr("Unlimited").to_string(),
                    FrameRate::Fixed(fps) => format!("{fps} fps"),
                })
            },
            {
                let v = view.clone();
                move |value: SharedString, cx: &mut App| {
                    if value.as_ref() == "custom" {
                        v.update(cx, |view, _| view.custom_frame_rate = true);
                        return;
                    }
                    v.update(cx, |view, _| view.custom_frame_rate = false);
                    if let Some(rate) = FrameRate::parse(value.as_ref()) {
                        command(TrayCommand::FrameRate(rate));
                    }
                }
            },
        ),
    );
    if !custom_shown {
        return vec![rate];
    }
    let v = view.clone();
    let custom = SettingItem::new(
        tr("Custom frame rate"),
        SettingField::number_input(
            NumberFieldOptions {
                min: 0.0,
                max: f64::from(FrameRate::MAX_FPS),
                step: 1.0,
            },
            move |cx: &App| match v.read(cx).snapshot.settings.frame_rate {
                FrameRate::Fixed(fps) => f64::from(fps),
                FrameRate::Display | FrameRate::Unlimited => 60.0,
            },
            |value: f64, _cx: &mut App| {
                let fps = value.round().clamp(0.0, f64::from(FrameRate::MAX_FPS)) as u32;
                command(TrayCommand::FrameRate(if fps == 0 {
                    FrameRate::Unlimited
                } else {
                    FrameRate::Fixed(fps)
                }));
            },
        ),
    )
    .description(tr(
        "0 means unlimited; common values are 30, 60, 120 and 144.",
    ));
    vec![rate, custom]
}

fn motion_page(view: &Entity<SettingsView>) -> SettingPage {
    SettingPage::new(tr("Motion"))
        .icon(Icon::new(IconName::RefreshCw))
        .group(SettingGroup::new().items([
            choice_item::<MotionPreset>(view, "Speed"),
            choice_item::<BouncePreset>(view, "Bounce"),
        ]))
}

fn clock_page(view: &Entity<SettingsView>) -> SettingPage {
    SettingPage::new(tr("Clock & position"))
        .icon(Icon::new(IconName::Calendar))
        .group(SettingGroup::new().items([
            choice_item::<ClockFormat>(view, "Time format"),
            bool_item(
                view,
                "Seconds",
                |snapshot| snapshot.settings.show_seconds,
                TrayCommand::ShowSeconds,
            ),
            choice_item::<f32>(view, "Top gap"),
            choice_item::<DockAnchor>(view, "Dock position"),
        ]))
}

fn music_page(view: &Entity<SettingsView>) -> SettingPage {
    SettingPage::new(tr("Music & lyrics"))
        .icon(Icon::new(IconName::Mic))
        .group(SettingGroup::new().items([
            choice_item::<LyricsMode>(view, "Lyrics"),
            bool_item(
                view,
                "Compact lyrics",
                |snapshot| snapshot.settings.compact_lyrics,
                TrayCommand::CompactLyrics,
            ),
            lyric_offset_item(view),
        ]))
}

fn application_page(view: &Entity<SettingsView>) -> SettingPage {
    SettingPage::new(tr("Application"))
        .icon(Icon::new(IconName::Settings2))
        .group(SettingGroup::new().items([
            bool_item(
                view,
                "Start with Windows",
                |snapshot| snapshot.autostart,
                |_| TrayCommand::ToggleAutostart,
            ),
            shortcut_item(view),
            choice_item::<Language>(view, "Language"),
            choice_item::<UpdateChannel>(view, "Update channel"),
            update_status_item(view),
            passthrough_item(view),
            action_item(
                "settings-folder",
                "Settings folder",
                TrayCommand::OpenSettingsFolder,
            ),
            action_item(
                "clear-lyrics-cache",
                "Clear lyrics cache",
                TrayCommand::ClearLyricsCache,
            ),
            action_item("reset", "Reset to defaults", TrayCommand::Reset),
        ]))
}

fn about_page() -> SettingPage {
    SettingPage::new(tr("About"))
        .icon(Icon::new(IconName::Info))
        .group(SettingGroup::new().item(SettingItem::render(|_, _, cx| {
            let settings_path = crate::settings::config_path()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| tr("unavailable").to_string());
            let tag = crate::update::applied_tag().unwrap_or_else(|| "local".to_string());
            v_flex()
                .gap_2()
                .w_full()
                .child(Label::new(concat!("HiyoDyna ", env!("CARGO_PKG_VERSION"))).text_lg())
                .child(Label::new(tr("A little space. More possibility.")))
                .child(
                    Label::new(format!(
                        "{} {tag} · {}",
                        tr("Update:"),
                        tr("AGPL-3.0 · github.com/hiyo41/HiyoDyna")
                    ))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
                )
                .child(
                    Label::new(format!("{} {settings_path}", tr("Settings:")))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    Label::new(format!(
                        "{} {}",
                        tr("Update log:"),
                        crate::update::log_path()
                    ))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
                )
                .child(
                    Button::new("copy-diagnostics")
                        .outline()
                        .label(tr("Copy diagnostics"))
                        .on_click(|_, _, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                crate::report::full_diagnostics().join("\r\n"),
                            ));
                        }),
                )
        })))
}

// ---------------------------------------------------------------------------
// Custom rows
// ---------------------------------------------------------------------------

fn action_item(id: &'static str, label: &'static str, value: TrayCommand) -> SettingItem {
    SettingItem::render(move |_, _, _| {
        Button::new(id)
            .outline()
            .label(tr(label))
            .on_click(move |_, _, _| command(value))
    })
    .keywords([label])
}

fn passthrough_item(view: &Entity<SettingsView>) -> SettingItem {
    let v = view.clone();
    SettingItem::render(move |_, _, cx| {
        let view = v.read(cx);
        let label = if view.snapshot.shortcut_available {
            format!(
                "{} ({})",
                tr("Fade and click through"),
                view.snapshot.settings.shortcut.label()
            )
        } else {
            tr("Fade and click through").to_string()
        };
        Button::new("passthrough")
            .outline()
            .label(label)
            .on_click(|_, _, _| command(TrayCommand::TogglePassthrough))
    })
}

fn shortcut_item(view: &Entity<SettingsView>) -> SettingItem {
    let v = view.clone();
    SettingItem::render(move |_, _, cx| {
        let (current, active, pending, feedback) = {
            let view = v.read(cx);
            (
                view.snapshot.settings.shortcut,
                view.capture.active,
                view.capture.pending,
                view.capture.feedback,
            )
        };
        v_flex()
            .gap_2()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("capture-shortcut")
                            .outline()
                            .label(current.label())
                            .on_click({
                                let v = v.clone();
                                move |_, window, cx| {
                                    let focus = v.read(cx).focus_handle.clone();
                                    window.focus(&focus, cx);
                                    v.update(cx, |view, cx| {
                                        view.begin_capture();
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .when(active, |this| {
                        this.child(
                            Label::new(
                                pending
                                    .map(Shortcut::label)
                                    .unwrap_or_else(|| "…".to_string()),
                            )
                            .text_sm(),
                        )
                        .child(
                            Button::new("apply-shortcut")
                                .primary()
                                .label(tr("Apply"))
                                .disabled(pending.is_none())
                                .on_click({
                                    let v = v.clone();
                                    move |_, _, cx| {
                                        v.update(cx, |view, cx| view.apply_capture(cx));
                                    }
                                }),
                        )
                        .child(
                            Button::new("cancel-shortcut")
                                .outline()
                                .label(tr("Cancel"))
                                .on_click({
                                    let v = v.clone();
                                    move |_, _, cx| {
                                        v.update(cx, |view, cx| {
                                            view.cancel_capture();
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                    })
                    .child(
                        Button::new("default-shortcut")
                            .ghost()
                            .label(tr("Restore default shortcut"))
                            .on_click(|_, _, _| {
                                command(TrayCommand::Shortcut(Shortcut::default()))
                            }),
                    ),
            )
            .when(feedback != CaptureFeedback::Idle, |this| {
                this.child(Label::new(feedback.text()).text_sm().text_color(
                    if feedback.is_error() {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    },
                ))
            })
    })
    .keywords(["shortcut", "hotkey", "keyboard"])
}

fn update_status_item(view: &Entity<SettingsView>) -> SettingItem {
    let v = view.clone();
    SettingItem::render(move |_, _, cx| {
        let status = v.read(cx).updates.status().clone();
        let checking = matches!(status, crate::update::CheckStatus::Checking);
        let url = release_url(&status).map(str::to_string);
        h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(if checking {
                Spinner::new().into_any_element()
            } else {
                Label::new(update_summary(&status))
                    .text_sm()
                    .into_any_element()
            })
            .child(
                Button::new("check-update")
                    .outline()
                    .label(tr(if checking {
                        "Checking..."
                    } else {
                        "Check for updates"
                    }))
                    .disabled(checking)
                    .on_click({
                        let v = v.clone();
                        move |_, _, cx| {
                            v.update(cx, |view, cx| {
                                view.updates.start();
                                cx.notify();
                            });
                        }
                    }),
            )
            .when_some(url, |this, url| {
                this.child(
                    Button::new("open-release")
                        .ghost()
                        .label(tr("Open release page"))
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            })
    })
    .keywords(["update", "release", "version"])
}

fn lyric_offset_item(view: &Entity<SettingsView>) -> SettingItem {
    let v = view.clone();
    SettingItem::new(
        tr("Timing offset"),
        SettingField::number_input(
            NumberFieldOptions {
                min: -10.0,
                max: 10.0,
                step: 0.1,
            },
            move |cx: &App| v.read(cx).snapshot.settings.lyric_offset_ms as f64 / 1000.0,
            |value: f64, _cx: &mut App| {
                command(TrayCommand::LyricOffset(
                    ((value * 1000.0).round() as i32).clamp(-10_000, 10_000),
                ));
            },
        ),
    )
    .description(tr("Shift lyrics earlier or later, in seconds."))
}

// ---------------------------------------------------------------------------
// Status and key helpers
// ---------------------------------------------------------------------------

fn update_summary(status: &crate::update::CheckStatus) -> String {
    use crate::update::CheckStatus;
    match status {
        CheckStatus::Idle => tr("Check for a published release.").into(),
        CheckStatus::Checking => tr("Checking for updates...").into(),
        CheckStatus::UpToDate { tag, .. } => tr("Up to date: {tag}").replace("{tag}", tag),
        CheckStatus::Available { tag, .. } => tr("Update available: {tag}").replace("{tag}", tag),
        CheckStatus::LatestPublished { tag, .. } => {
            tr("Latest published release: {tag}").replace("{tag}", tag)
        }
        CheckStatus::NoReleases => tr("No published release.").into(),
        CheckStatus::Error(_) => tr("Unable to check for updates. Please try again.").into(),
    }
}

fn release_url(status: &crate::update::CheckStatus) -> Option<&str> {
    use crate::update::CheckStatus;
    match status {
        CheckStatus::UpToDate { url, .. }
        | CheckStatus::Available { url, .. }
        | CheckStatus::LatestPublished { url, .. } => Some(url),
        _ => None,
    }
}

/// A shortcut the OS will accept: valid, and not reserved for the system.
fn is_capturable(shortcut: Shortcut) -> bool {
    shortcut.is_valid()
        && shortcut.key != 0x7b // F12 is reserved for the debugger.
        && !(shortcut.key == 0x73 && shortcut.modifiers & 1 != 0) // Alt+F4.
        && !(shortcut.key == 0x2e && shortcut.modifiers & 3 == 3) // Secure attention.
        && !(shortcut.key == 0x4c && shortcut.modifiers & 8 != 0) // Workstation lock.
}

fn shortcut_modifiers(modifiers: Modifiers) -> u32 {
    u32::from(modifiers.alt)
        | (u32::from(modifiers.control) << 1)
        | (u32::from(modifiers.shift) << 2)
        | (u32::from(modifiers.platform) << 3)
}

fn shortcut_from_keystroke(keystroke: &Keystroke) -> Option<Shortcut> {
    let key = match keystroke.key.as_str() {
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2d,
        "delete" => 0x2e,
        name if name.starts_with('f') => {
            let number: u32 = name.get(1..)?.parse().ok()?;
            (1..=24).contains(&number).then_some(0x6f + number)?
        }
        name => {
            let mut chars = name.chars();
            let first = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            match first.to_ascii_uppercase() {
                key @ ('0'..='9' | 'A'..='Z') => key as u32,
                _ => return None,
            }
        }
    };
    let shortcut = Shortcut {
        modifiers: shortcut_modifiers(keystroke.modifiers),
        key,
    };
    shortcut.is_valid().then_some(shortcut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keystrokes_map_to_win32_shortcut_codes() {
        let shortcut = shortcut_from_keystroke(&Keystroke {
            modifiers: Modifiers {
                control: true,
                alt: true,
                ..Modifiers::none()
            },
            key: "d".into(),
            key_char: Some("d".into()),
        });
        assert_eq!(
            shortcut,
            Some(Shortcut {
                modifiers: 3,
                key: 0x44
            })
        );
        let f9 = shortcut_from_keystroke(&Keystroke {
            modifiers: Modifiers {
                control: true,
                shift: true,
                ..Modifiers::none()
            },
            key: "f9".into(),
            key_char: None,
        });
        assert_eq!(
            f9,
            Some(Shortcut {
                modifiers: 6,
                key: 0x78
            })
        );
        // Modifier-less keys and unmapped names never become shortcuts.
        assert_eq!(
            shortcut_from_keystroke(&Keystroke {
                modifiers: Modifiers::none(),
                key: "a".into(),
                key_char: Some("a".into()),
            }),
            None
        );
        assert_eq!(
            shortcut_from_keystroke(&Keystroke {
                modifiers: Modifiers {
                    control: true,
                    ..Modifiers::none()
                },
                key: "escape".into(),
                key_char: None,
            }),
            None
        );
    }

    #[test]
    fn reserved_system_shortcuts_are_rejected() {
        for (modifiers, key) in [
            (0, 0x7b), // F12
            (1, 0x73), // Alt+F4
            (3, 0x2e), // Ctrl+Alt+Delete
            (8, 0x4c), // Win+L
        ] {
            assert!(!is_capturable(Shortcut { modifiers, key }));
        }
        assert!(is_capturable(Shortcut::default()));
    }

    #[test]
    fn every_choice_option_round_trips_through_its_key() {
        macro_rules! round_trip {
            ($type:ty, $value:expr) => {{
                let value: $type = $value;
                assert_eq!(<$type>::parse(value.key()), Some(value));
            }};
        }
        round_trip!(AccentPreset, AccentPreset::Mint);
        round_trip!(MotionPreset, MotionPreset::Fast);
        round_trip!(BouncePreset, BouncePreset::High);
        round_trip!(ClockFormat, ClockFormat::TwelveHour);
        round_trip!(DockAnchor, DockAnchor::Right);
        round_trip!(LyricsMode, LyricsMode::Words);
        round_trip!(UpdateChannel, UpdateChannel::Stable);
        round_trip!(Language, Language::Vietnamese);
        round_trip!(f32, 16.0);
    }

    mod ui {
        use super::super::*;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions};

        #[gpui_kit::test]
        async fn the_settings_window_renders_and_exits_through_the_island_bridge(
            cx: &mut TestAppContext,
        ) {
            let _ = crate::preferences::take_commands();
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::preferences::theme::install(cx);
            });
            let (_sender, receiver) = smol::channel::unbounded();
            let snapshot = Snapshot {
                settings: AppSettings::default(),
                shortcut_available: true,
                autostart: false,
            };
            let (handle, _view) = cx
                .update(|cx| {
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                Default::default(),
                                size(px(860.0), px(700.0)),
                            ))),
                            ..TitleBar::window_options()
                        },
                        cx,
                        move |window, cx| {
                            cx.new(|cx| SettingsView::new(snapshot, receiver, window, cx))
                        },
                    )
                })
                .await
                .expect("open the settings window");
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("exit").visible(), "the footer renders");
                window.click("exit", cx);
            })
            .unwrap();
            assert_eq!(
                crate::preferences::take_commands(),
                vec![TrayCommand::Exit],
                "a footer click reaches the Island command queue"
            );
            crate::preferences::VISIBLE.store(false, Ordering::Release);
        }
    }
}
