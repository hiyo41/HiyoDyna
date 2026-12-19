//! The GPUI Find lyrics window: search fields, provider results, and the
//! selection that is handed back to the Island.

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TaskExt as _, Window, WindowBounds,
    WindowOptions, div, prelude::FluentBuilder as _, px, size,
};

use super::Track;
use super::UiUpdate;
use super::engine::{EngineEvent, SearchEngine, SearchOutcome, SelectOutcome};
use crate::i18n::tr;
use crate::lyric_provider::SearchResult;

pub(super) fn run(track: Track, accent: [u8; 3], receiver: smol::channel::Receiver<UiUpdate>) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            crate::preferences::theme::install(cx);
            crate::preferences::theme::apply_accent_color(accent, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(700.0), px(560.0)), cx)),
                window_min_size: Some(size(px(440.0), px(380.0))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let receiver = receiver;
                cx.new(|cx| FindLyricsView::new(track, receiver, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

struct FindLyricsView {
    track: Track,
    title: Entity<InputState>,
    artist: Entity<InputState>,
    engine: SearchEngine,
    results: Vec<SearchResult>,
    selected: Option<usize>,
    status: SharedString,
    status_error: bool,
    busy: bool,
    fetching: bool,
    focus_handle: FocusHandle,
}

impl FindLyricsView {
    fn new(
        track: Track,
        receiver: smol::channel::Receiver<UiUpdate>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Title"))
                .default_value(track.title.clone())
        });
        let artist = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Artist"))
                .default_value(track.artist.clone())
        });
        let focus_handle = cx.focus_handle();
        for input in [&title, &artist] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.search(window, cx);
                }
            })
            .detach();
        }
        super::VISIBLE.store(true, Ordering::Release);
        // Island -> window updates.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(update) = receiver.recv().await {
                match update {
                    UiUpdate::Sync(track) => {
                        let Some(entity) = this.upgrade() else { break };
                        let _ = cx.update(|window, cx| {
                            entity.update(cx, |view, cx| view.sync(track, window, cx));
                        });
                    }
                    UiUpdate::Focus => {
                        let _ = cx.update(|window, cx| {
                            cx.activate(true);
                            window.activate_window();
                        });
                    }
                    UiUpdate::Accent(accent) => {
                        let _ = cx.update(|_, cx| {
                            crate::preferences::theme::apply_accent_color(accent, cx);
                        });
                    }
                    UiUpdate::Language => {
                        let Some(entity) = this.upgrade() else { break };
                        let _ = cx.update(|_, cx| entity.update(cx, |_, cx| cx.notify()));
                    }
                    UiUpdate::Quit => {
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
        // Worker results and the loading state.
        cx.spawn_in(window, async move |this, cx| {
            let Ok(executor) = cx.update(|_, cx| cx.background_executor().clone()) else {
                return;
            };
            loop {
                executor.timer(Duration::from_millis(80)).await;
                let Some(entity) = this.upgrade() else { break };
                let close = std::cell::Cell::new(false);
                let alive = cx.update(|window, cx| {
                    // The window is removed only after the entity update
                    // returns: destroying it while the view is borrowed would
                    // reenter the drop of the borrowed state.
                    entity.update(cx, |view, cx| close.set(!view.poll(cx)));
                    if close.get() {
                        window.remove_window();
                    }
                });
                if alive.is_err() || close.get() {
                    break;
                }
            }
        })
        .detach();
        let focus = title.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        Self {
            engine: SearchEngine::new(&track),
            track,
            title,
            artist,
            results: Vec::new(),
            selected: None,
            status: tr("Enter a title and artist, then choose Search.").into(),
            status_error: false,
            busy: false,
            fetching: false,
            focus_handle,
        }
    }

    /// Applies a track update from the Island.
    fn sync(&mut self, track: Track, window: &mut Window, cx: &mut Context<'_, Self>) {
        if track == self.track {
            return;
        }
        self.track = track;
        let (title, artist) = (self.track.title.clone(), self.track.artist.clone());
        self.title
            .update(cx, |input, cx| input.set_value(title, window, cx));
        self.artist
            .update(cx, |input, cx| input.set_value(artist, window, cx));
        self.engine.set_target(&self.track);
        self.results.clear();
        self.selected = None;
        self.busy = false;
        self.fetching = false;
        self.status = if self.track.key.is_empty() {
            SharedString::default()
        } else {
            tr("Playback changed. Search again to choose lyrics for the current track.").into()
        };
        self.status_error = false;
        cx.notify();
    }

    fn set_status(&mut self, status: impl Into<SharedString>, error: bool) {
        self.status = status.into();
        self.status_error = error;
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let title = self.title.read(cx).value().trim().to_string();
        let artist = self.artist.read(cx).value().trim().to_string();
        crate::debug_log::log(
            "input",
            &format!(
                "lyric search title_len={} artist_len={}",
                title.len(),
                artist.len()
            ),
        );
        if title.is_empty() {
            self.set_status(tr("Enter a song title to search."), true);
            let focus = self.title.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        match self.engine.search(&title, &artist) {
            SearchOutcome::Started => {
                self.results.clear();
                self.selected = None;
                self.busy = true;
                self.fetching = false;
                self.set_status(tr("Searching lyric providers..."), false);
            }
            SearchOutcome::Busy => {
                self.set_status(tr("Some providers are unavailable. Try again."), true);
            }
            SearchOutcome::Failed(error) => {
                crate::report::trouble(&format!("could not start lyric search: {error}"));
                self.set_status(tr("Lyrics request failed. Please try again."), true);
            }
        }
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<'_, Self>) {
        if !self.engine.has_track() {
            self.set_status(
                tr("Play a media track before applying lyrics. You can still search."),
                true,
            );
            cx.notify();
            return;
        }
        let Some(index) = self.selected else {
            self.set_status(tr("Select a match, then Use selected lyrics."), false);
            cx.notify();
            return;
        };
        match self.engine.select(index) {
            SelectOutcome::Started => {
                self.fetching = true;
                self.set_status(tr("Fetching selected lyrics..."), false);
            }
            SelectOutcome::Busy => {
                self.set_status(tr("Some providers are unavailable. Try again."), true);
            }
            SelectOutcome::NoTrack => {
                self.set_status(
                    tr("Play a media track before applying lyrics. You can still search."),
                    true,
                );
            }
            SelectOutcome::Unavailable => {}
        }
        cx.notify();
    }

    /// Drains worker events; returns false when the window should close.
    fn poll(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let mut keep = true;
        let events = self.engine.poll();
        let changed = !events.is_empty();
        for event in events {
            match event {
                EngineEvent::Results(count) => {
                    self.results = self.engine.results().to_vec();
                    self.selected = (count > 0).then_some(0);
                    self.busy = false;
                    self.fetching = false;
                    if count == 0 {
                        self.set_status(
                            tr("No synchronized lyrics found. Try a different title or artist."),
                            true,
                        );
                    } else {
                        let summary = if count == 1 {
                            tr("{count} result. Choose a match, then Use selected lyrics.")
                        } else {
                            tr("{count} results. Choose a match, then Use selected lyrics.")
                        };
                        self.set_status(summary.replace("{count}", &count.to_string()), false);
                    }
                }
                EngineEvent::Error(error) => {
                    self.busy = false;
                    self.fetching = false;
                    crate::report::trouble(&format!("lyrics request failed: {error}"));
                    self.set_status(
                        tr("Lyrics request failed: {error}").replace(
                            "{error}",
                            &crate::i18n::provider_error_in(
                                crate::i18n::resolved_language(),
                                &error,
                            ),
                        ),
                        true,
                    );
                }
                EngineEvent::Warning(warning) => {
                    crate::debug_log::warning!(
                        "lyric-search",
                        "lyrics search incomplete: {warning}"
                    );
                    let count = self.results.len();
                    if count == 0 {
                        self.set_status(tr("No synchronized lyrics found; search incomplete. Some providers are unavailable. Try again."), true);
                    } else {
                        self.set_status(
                            tr("{count} result(s); some providers could not be reached.")
                                .replace("{count}", &count.to_string()),
                            false,
                        );
                    }
                }
                EngineEvent::Selected(selection) => {
                    super::deliver(selection);
                    keep = false;
                }
            }
        }
        if changed {
            cx.notify();
        }
        keep
    }

    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.selected = Some(index);
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        if self.results.is_empty() {
            return;
        }
        let current = self.selected.unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, self.results.len() as isize - 1);
        self.selected = Some(next as usize);
        cx.notify();
    }
}

impl Focusable for FindLyricsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FindLyricsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (foreground, muted, border, danger, primary) = (
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.danger,
            theme.primary,
        );
        let selected = self.selected;
        let rows = self.results.iter().enumerate().map(|(index, result)| {
            result_row(result, selected == Some(index), primary, muted, border)
                .id(SharedString::from(format!("result-{index}")))
                .role(Role::Button)
                .aria_label(SharedString::from(format!(
                    "{}: {}",
                    result.artist, result.title
                )))
                .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
        });
        let empty = self.results.is_empty();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(foreground)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // While a text field has focus, keys belong to the field;
                // only Escape still closes the window.
                let typing = this.title.read(cx).focus_handle(cx).is_focused(window)
                    || this.artist.read(cx).focus_handle(cx).is_focused(window);
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    _ if typing => {}
                    "up" => this.move_selection(-1, cx),
                    "down" => this.move_selection(1, cx),
                    "enter" => this.apply(cx),
                    _ => {}
                }
            }))
            .child(
                TitleBar::new().child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(IconName::Search))
                        .child(Label::new(tr("Search lyrics - HiyoDyna"))),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .p_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(Label::new(tr("Title")).text_sm())
                            .child(Input::new(&self.title)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(Label::new(tr("Artist")).text_sm())
                            .child(Input::new(&self.artist)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("search")
                                    .primary()
                                    .label(tr("Search lyrics"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.search(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("cancel")
                                    .outline()
                                    .label(tr("Cancel"))
                                    .on_click(|_, window, _| window.remove_window()),
                            ),
                    )
                    .child(
                        div()
                            .id("results")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .border_1()
                            .border_color(border)
                            .rounded_lg()
                            .when(empty, |this| {
                                this.child(
                                    h_flex().size_full().justify_center().items_center().child(
                                        Label::new(if self.busy {
                                            tr("Searching lyric providers...")
                                        } else {
                                            tr("Enter a title and artist, then choose Search.")
                                        })
                                        .text_color(muted),
                                    ),
                                )
                            })
                            .children(rows),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .min_h(px(20.0))
                            .when(self.busy || self.fetching, |this| {
                                this.child(Spinner::new().xsmall())
                            })
                            .child(
                                Label::new(self.status.clone())
                                    .text_sm()
                                    .text_color(if self.status_error { danger } else { muted }),
                            ),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("apply")
                                .primary()
                                .label(tr("Use selected lyrics"))
                                .disabled(self.selected.is_none() || self.fetching)
                                .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                        ),
                    ),
            )
    }
}

fn result_row(
    result: &SearchResult,
    selected: bool,
    primary: gpui_kit::Hsla,
    muted: gpui_kit::Hsla,
    border: gpui_kit::Hsla,
) -> gpui_kit::Div {
    let duration = if result.duration > 0.0 {
        let total = result.duration.round() as u64;
        format!("{}:{:02}", total / 60, total % 60)
    } else {
        String::new()
    };
    let mut detail = result.artist.clone();
    if !result.album.is_empty() {
        detail.push_str(" · ");
        detail.push_str(&result.album);
    }
    h_flex()
        .w_full()
        .gap_3()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(border)
        .cursor_pointer()
        .when(selected, |this| this.bg(primary.opacity(0.16)))
        .hover(|this| this.bg(primary.opacity(0.08)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    Label::new(result.title.clone())
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::MEDIUM),
                )
                .child(Label::new(detail).text_xs().text_color(muted)),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Label::new(result.source.clone())
                        .text_xs()
                        .text_color(primary),
                )
                .when(!result.timing.is_empty(), |this| {
                    this.child(
                        Label::new(result.timing.clone())
                            .text_xs()
                            .text_color(muted),
                    )
                })
                .when(!duration.is_empty(), |this| {
                    this.child(Label::new(duration).text_xs().text_color(muted))
                }),
        )
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions};

    use super::*;

    /// Restores the interface language when the test ends.
    struct LanguageGuard(crate::i18n::Language);

    impl Drop for LanguageGuard {
        fn drop(&mut self) {
            crate::i18n::set_language(self.0);
        }
    }

    #[gpui_kit::test]
    async fn the_window_validates_an_empty_title_before_searching(cx: &mut TestAppContext) {
        let _language = LanguageGuard(crate::i18n::language());
        crate::i18n::set_language(crate::i18n::Language::English);
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::preferences::theme::install(cx);
        });
        let (_sender, receiver) = smol::channel::unbounded();
        let track = Track {
            key: "track".into(),
            generation: 1,
            title: String::new(),
            artist: "Artist".into(),
        };
        let (handle, view) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            Default::default(),
                            size(px(700.0), px(560.0)),
                        ))),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| cx.new(|cx| FindLyricsView::new(track, receiver, window, cx)),
                )
            })
            .await
            .expect("open the find lyrics window");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // An empty title is rejected locally; no provider worker starts.
            window.click("search", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(
                view.status.as_ref(),
                "Enter a song title to search.",
                "status after clicking search"
            );
            assert!(!view.busy, "validation must not start a search");
        });
        // Cancel must actually close the window, not just hide its content.
        cx.update_window(handle, |_, window, cx| {
            window.click("cancel", cx);
        })
        .unwrap();
        cx.update(|cx| {
            assert!(
                cx.windows().is_empty(),
                "Cancel removes the window from the application"
            );
        });
        super::super::VISIBLE.store(false, Ordering::Release);
    }
}
