use super::{
    browser::can_browse,
    models::{FolderCheckAction, Models, SettingsDraft, SyncUiPhase},
};
use crate::{
    i18n::{Lang, strings},
    settings::Settings,
    sync::{CompareResult, SyncAction, SyncDirection},
    worker::{DeviceCommand, SyncStage},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IndexPath, Sizable, Size, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    list::ListItem,
    progress::Progress,
    scroll::Scrollbar,
    select::{Select, SelectEvent, SelectItem, SelectState},
    table::{Column, DataTable, TableDelegate, TableState},
    tooltip::Tooltip,
    tree::{Tree, TreeEvent, TreeItem, TreeState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder, *};
use std::sync::atomic::Ordering;

const LANGUAGES: [Lang; 3] = [Lang::En, Lang::Ja, Lang::ZhCn];
type Options = SelectState<Vec<SharedString>>;

const DIALOG_BUTTON_KEYS: &str = "IHaulDialogButtons";

pub(crate) fn bind_button_keys(cx: &mut App) {
    // Let GPUI's Button handle Enter on key release inside button-only scopes.
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some(DIALOG_BUTTON_KEYS))]);
}

fn move_button_focus<const N: usize>(
    handles: [FocusHandle; N],
    enabled: [bool; N],
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    move |event, window, cx| {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some(current) = handles.iter().position(|handle| handle.is_focused(window)) else {
            return;
        };
        let next = match event.keystroke.key.as_str() {
            "left" => (0..current).rev().find(|&i| enabled[i]),
            "right" => (current + 1..N).find(|&i| enabled[i]),
            _ => return,
        };
        if let Some(next) = next {
            handles[next].focus(window, cx);
        }
        cx.stop_propagation();
    }
}

struct SettingsDialog {
    models: Entity<Models>,
    draft: SettingsDraft,
    languages: Entity<Options>,
    themes: Entity<Options>,
    concurrency: Entity<Options>,
    _subscriptions: [Subscription; 3],
}
impl Render for SettingsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = strings(self.draft.lang);
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(s.settings_language))
                    .child(div().w(px(150.)).child(Select::new(&self.languages))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(s.settings_theme))
                    .child(div().w(px(150.)).child(Select::new(&self.themes))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(s.settings_threads))
                    .child(div().w(px(150.)).child(Select::new(&self.concurrency))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(s.settings_open_top_favorite))
                    .child(
                        div().w(px(150.)).child(
                            Checkbox::new("favorite-autostart")
                                .checked(self.draft.open_top_favorite)
                                .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                    view.draft.open_top_favorite = *checked;
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("defaults")
                            .label(s.settings_reset_defaults)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.draft = SettingsDraft {
                                    concurrency: Settings::default().concurrency,
                                    theme: crate::theme::DEFAULT.to_owned(),
                                    ..Default::default()
                                };
                                view.languages.update(cx, |select, cx| {
                                    select.set_selected_index(Some(IndexPath::new(0)), window, cx)
                                });
                                view.themes.update(cx, |select, cx| {
                                    select.set_selected_index(Some(IndexPath::new(0)), window, cx)
                                });
                                view.concurrency.update(cx, |select, cx| {
                                    select.set_selected_index(
                                        Some(IndexPath::new(view.draft.concurrency - 1)),
                                        window,
                                        cx,
                                    )
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("cancel")
                                    .label(s.btn_cancel)
                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                            )
                            .child(Button::new("save").primary().label(s.btn_ok).on_click(
                                cx.listener(|view, _, w, cx| {
                                    view.models.update(cx, |state, cx| {
                                        let language_changed =
                                            state.settings.lang != view.draft.lang;
                                        state.settings.lang = view.draft.lang;
                                        state.settings.theme =
                                            crate::theme::apply(&view.draft.theme, cx);
                                        gpui_kit::component::set_locale(view.draft.lang.locale());
                                        state.settings.concurrency = view.draft.concurrency;
                                        state.settings.open_top_favorite_on_startup =
                                            view.draft.open_top_favorite;
                                        if language_changed {
                                            state.rebuild_display();
                                        }
                                        state.settings.save();
                                        state.refresh_views(cx);
                                        if let Some(views) = &state.views {
                                            App::notify(cx, views.device);
                                        }
                                    });
                                    #[cfg(windows)]
                                    crate::windows_titlebar::sync_native_titlebar_theme(w, cx);
                                    w.close_dialog(cx);
                                }),
                            )),
                    ),
            )
    }
}

pub(super) fn open_settings(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let settings = &models.read(cx).settings;
    let draft = SettingsDraft {
        lang: settings.lang,
        theme: settings.theme.clone(),
        concurrency: settings.concurrency,
        open_top_favorite: settings.open_top_favorite_on_startup,
    };
    let title = strings(draft.lang).settings_title;
    let languages = cx.new(|cx| {
        SelectState::new(
            LANGUAGES
                .iter()
                .map(|lang| SharedString::from(lang.label()))
                .collect::<Vec<_>>(),
            LANGUAGES
                .iter()
                .position(|lang| *lang == draft.lang)
                .map(IndexPath::new),
            window,
            cx,
        )
    });
    let themes = cx.new(|cx| {
        SelectState::new(
            crate::theme::NAMES.map(SharedString::from).to_vec(),
            crate::theme::NAMES
                .iter()
                .position(|name| *name == draft.theme)
                .map(IndexPath::new),
            window,
            cx,
        )
    });
    let concurrency = cx.new(|cx| {
        SelectState::new(
            (1..=8)
                .map(|number| SharedString::from(number.to_string()))
                .collect::<Vec<_>>(),
            Some(IndexPath::new(draft.concurrency - 1)),
            window,
            cx,
        )
    });
    let view = cx.new(|cx| {
        let lang = cx.subscribe(
            &languages,
            |this: &mut SettingsDialog, _, event: &SelectEvent<Vec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(language) = LANGUAGES
                        .iter()
                        .find(|language| language.label() == value.as_str())
                {
                    this.draft.lang = *language;
                    cx.notify();
                }
            },
        );
        let workers = cx.subscribe(
            &concurrency,
            |this: &mut SettingsDialog, _, event: &SelectEvent<Vec<SharedString>>, _| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Ok(count) = value.parse()
                {
                    this.draft.concurrency = count;
                }
            },
        );
        let theme = cx.subscribe(
            &themes,
            |this: &mut SettingsDialog, _, event: &SelectEvent<Vec<SharedString>>, _| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.draft.theme = value.to_string();
                }
            },
        );
        SettingsDialog {
            models: models.clone(),
            draft,
            languages,
            concurrency,
            themes,
            _subscriptions: [lang, theme, workers],
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .centered()
            .title(title)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
}

struct AboutDialog {
    buttons: [FocusHandle; 3],
    strings: &'static crate::i18n::S,
    icon: std::sync::Arc<Image>,
}

impl Render for AboutDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.strings;
        v_flex()
            .key_context(DIALOG_BUTTON_KEYS)
            .on_key_down(move_button_focus(self.buttons.clone(), [true; 3]))
            .gap_2()
            .items_center()
            .child(
                img(self.icon.clone())
                    .size(px(48.))
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("iHaul"),
            )
            .child(div().text_color(cx.theme().muted_foreground).child(format!(
                "{} {}",
                s.about_version,
                env!("CARGO_PKG_VERSION")
            )))
            .child(
                Button::new("site")
                    .track_focus(&self.buttons[0])
                    .secondary()
                    .w_full()
                    .max_w(px(240.))
                    .label(s.about_github)
                    .on_click(|_, _, cx| cx.open_url("https://github.com/cbz-tools/iHaul")),
            )
            .child(
                Button::new("release")
                    .track_focus(&self.buttons[1])
                    .secondary()
                    .w_full()
                    .max_w(px(240.))
                    .label(s.about_latest_release)
                    .on_click(|_, _, cx| {
                        cx.open_url("https://github.com/cbz-tools/iHaul/releases/latest")
                    }),
            )
            .child(
                close_button(s.about_close)
                    .primary()
                    .track_focus(&self.buttons[2]),
            )
    }
}

pub(super) fn open_about(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let s = models.read(cx).strings();
    let buttons = std::array::from_fn(|_| cx.focus_handle());
    let close_focus = buttons[2].clone();
    let view = cx.new(|_| AboutDialog {
        strings: s,
        icon: std::sync::Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../assets/app_icon.png").to_vec(),
        )),
        buttons,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .centered()
            .title(s.about_title)
            .overlay_closable(false)
            .child(view.clone())
    });
    close_focus.focus(window, cx);
}

struct DeleteDialog {
    buttons: [FocusHandle; 2],
    models: Entity<Models>,
    bundle_id: String,
    path: String,
    generation: u64,
    files: Vec<(String, Option<crate::device::DeleteKind>)>,
}

impl DeleteDialog {
    fn confirm(&mut self, cx: &mut App) -> bool {
        self.models.update(cx, |state, cx| {
            if state.session.generation != self.generation
                || state.selected_bundle_id().as_deref() != Some(&self.bundle_id)
                || state.browser.current_path != self.path
                || !can_browse(state)
            {
                return true;
            }
            let result = state.send_command(DeviceCommand::DeleteFiles {
                bundle_id: self.bundle_id.clone(),
                current_path: self.path.clone(),
                targets: self
                    .files
                    .iter()
                    .map(|(name, kind)| crate::device::DeleteTarget {
                        path: format!("{}/{name}", self.path),
                        kind: *kind,
                    })
                    .collect(),
            });
            if result.is_ok() {
                state.browser.selected_files.clear();
                state.browser.anchor_file = None;
                state.browser.cursor_file = None;
            } else {
                state.set_status(state.strings().sync_worker_unavailable.to_owned(), cx);
            }
            state.refresh_views(cx);
            true
        })
    }
}

impl Render for DeleteDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.models.read(cx).strings();
        let single = if self.files.len() == 1 {
            self.files.first()
        } else {
            None
        };
        let prompt = if self.files.len() == 1 {
            s.del_confirm_single.to_owned()
        } else {
            format!(
                "{}{}{}",
                s.del_confirm_pre_multi,
                self.files.len(),
                s.del_confirm_suf_multi
            )
        };
        v_flex()
            .gap_2()
            .child(prompt)
            .when(
                self.files
                    .iter()
                    .any(|(_, kind)| *kind == Some(crate::device::DeleteKind::Directory)),
                |body| body.child(s.del_warn_folder),
            )
            .when_some(single, |body, (name, kind)| {
                body.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(if *kind == Some(crate::device::DeleteKind::Directory) {
                                IconName::Folder
                            } else {
                                IconName::File
                            })
                            .with_size(Size::Medium),
                        )
                        .child(name.clone()),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .key_context(DIALOG_BUTTON_KEYS)
                    .on_key_down(move_button_focus(self.buttons.clone(), [true; 2]))
                    .gap_2()
                    .child(close_button(s.btn_cancel).track_focus(&self.buttons[0]))
                    .child(
                        Button::new("delete")
                            .track_focus(&self.buttons[1])
                            .danger()
                            .label(s.btn_delete)
                            .on_click(cx.listener(|view, _, w, cx| {
                                if view.confirm(cx) {
                                    w.close_dialog(cx);
                                }
                            })),
                    ),
            )
    }
}

pub(super) fn open_delete(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let state = models.read(cx);
    if !can_browse(state) || state.browser.selected_files.is_empty() {
        return;
    }
    let s = state.strings();
    let Some(bundle_id) = state.selected_bundle_id() else {
        return;
    };
    let path = state.browser.current_path.clone();
    let generation = state.session.generation;
    let mut files = state
        .browser
        .files
        .iter()
        .filter(|file| state.browser.selected_files.contains(&file.name))
        .map(|file| (file.name.clone(), file.kind))
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    if files.is_empty() {
        return;
    }
    let buttons = std::array::from_fn(|_| cx.focus_handle());
    let cancel_focus = buttons[0].clone();
    let view = cx.new(|_| DeleteDialog {
        buttons,
        models: models.clone(),
        bundle_id,
        path,
        generation,
        files,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .centered()
            .title(s.del_confirm_title)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
    cancel_focus.focus(window, cx);
}

struct NameDialog {
    model: Entity<Models>,
    input: Entity<InputState>,
    original: Option<String>,
    bundle: String,
    path: String,
    generation: u64,
    _input: Subscription,
}

impl NameDialog {
    fn valid(&self, cx: &App) -> bool {
        let value = self.input.read(cx).value();
        let value = value.trim();
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.contains(['/', '\\', '\0'])
            && self.original.as_deref() != Some(value)
    }

    fn submit(&self, window: &mut Window, cx: &mut App) {
        if !self.valid(cx) {
            return;
        }
        let value = self.input.read(cx).value();
        let name = value.trim();
        self.model.update(cx, |state, cx| {
            if self.generation != state.session.generation
                || state.selected_bundle_id().as_deref() != Some(&self.bundle)
                || !can_browse(state)
            {
                return;
            }
            if let Some(old) = &self.original {
                let _ = state.send_command(DeviceCommand::RenameFile {
                    bundle_id: self.bundle.clone(),
                    current_path: self.path.clone(),
                    old_abs: format!("{}/{old}", self.path),
                    new_abs: format!("{}/{name}", self.path),
                });
            } else {
                let _ = state.send_command(DeviceCommand::MkDir {
                    bundle_id: self.bundle.clone(),
                    current_path: self.path.clone(),
                    new_path: format!("{}/{name}", self.path),
                });
            }
            state.refresh_views(cx);
        });
        window.close_dialog(cx);
    }
}

impl Render for NameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.model.read(cx).strings();
        let label = if self.original.is_some() {
            s.btn_change
        } else {
            s.btn_create
        };
        v_flex()
            .gap_3()
            .when_some(self.original.as_ref(), |body, name| {
                body.child(format!("{}{name}", s.rename_current_prefix))
            })
            .child(Input::new(&self.input))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel")
                            .label(s.btn_cancel)
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm")
                            .primary()
                            .label(label)
                            .disabled(!self.valid(cx))
                            .on_click(cx.listener(|view, _, w, cx| view.submit(w, cx))),
                    ),
            )
    }
}

pub(super) fn open_rename(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    let state = models.read(cx);
    if state.browser.selected_files.len() != 1 {
        return;
    }
    let Some(name) = state.browser.selected_files.iter().next() else {
        return;
    };
    if state
        .browser
        .files
        .iter()
        .any(|entry| entry.is_dir && entry.name == *name)
    {
        return;
    }
    open_name(models, Some(name.clone()), window, cx);
}

pub(super) fn open_new_folder(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    open_name(models, None, window, cx);
}

fn open_name(models: &Entity<Models>, original: Option<String>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let state = models.read(cx);
    if !can_browse(state) {
        return;
    }
    let Some(bundle) = state.selected_bundle_id() else {
        return;
    };
    let path = state.browser.current_path.clone();
    let generation = state.session.generation;
    let s = state.strings();
    let title = if original.is_some() {
        s.rename_title
    } else {
        s.new_folder_title
    };
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(s.new_folder_hint)
            .default_value(original.clone().unwrap_or_default())
    });
    let view = cx.new(|cx| {
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this: &mut NameDialog, _, event, w, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.submit(w, cx),
                _ => {}
            },
        );
        NameDialog {
            model: models.clone(),
            input: input.clone(),
            original,
            bundle,
            path,
            generation,
            _input: subscription,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .centered()
            .title(title)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(view.clone())
    });
    input.read(cx).focus_handle(cx).focus(window, cx);
}

struct SyncResults {
    models: Entity<Models>,
    path_width: Pixels,
}

impl TableDelegate for SyncResults {
    fn columns_count(&self, _: &App) -> usize {
        3
    }

    fn rows_count(&self, cx: &App) -> usize {
        self.models.read(cx).sync.sync_differences.len()
    }

    fn column(&self, col: usize, cx: &App) -> Column {
        let s = self.models.read(cx).strings();
        let (key, label, width) = [
            ("path", s.sync_path_header, self.path_width.max(px(120.))),
            ("result", s.sync_result_header, px(130.)),
            ("action", s.sync_action_header, px(140.)),
        ][col];
        Column::new(key, label).width(width).resizable(true)
    }

    fn render_last_empty_col(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div().w(Scrollbar::width()).h_full().flex_none()
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let state = self.models.read(cx);
        let s = state.strings();
        let sync = &state.sync;
        let row = sync
            .sync_differences
            .get(row)
            .and_then(|&index| sync.sync_comparison.as_ref()?.rows.get(index));
        let value = row
            .map(|row| match col {
                0 => row.relative_path.clone(),
                1 => state.sync_device_text(match row.result {
                    CompareResult::Identical => s.sync_identical,
                    CompareResult::Different => s.sync_different,
                    CompareResult::LocalOnly => s.sync_local_only,
                    CompareResult::IphoneOnly => s.sync_iphone_only,
                    CompareResult::Error => s.sync_error,
                }),
                _ => row.error.clone().unwrap_or_else(|| {
                    match row.action {
                        SyncAction::Upload => s.sync_action_upload,
                        SyncAction::Download => s.sync_action_download,
                        SyncAction::Replace => s.sync_action_replace,
                        SyncAction::Keep => s.sync_action_keep,
                        SyncAction::CreateFolder => s.sync_action_create_folder,
                        SyncAction::Error => s.sync_action_error,
                    }
                    .to_owned()
                }),
            })
            .unwrap_or_default();
        let hint = value.clone();
        div()
            .id("comparison-value")
            .w_full()
            .truncate()
            .child(value)
            .when(col != 1, |cell| {
                cell.tooltip(move |_, cx| cx.new(|_| Tooltip::new(hint.clone())).into())
            })
    }
}

#[derive(Clone)]
struct DirectionOption {
    value: SyncDirection,
    label: SharedString,
}

impl SelectItem for DirectionOption {
    type Value = SyncDirection;

    fn value(&self) -> &SyncDirection {
        &self.value
    }

    fn title(&self) -> SharedString {
        self.label.clone()
    }
}

struct SyncDialog {
    models: Entity<Models>,
    results: Option<Entity<TableState<SyncResults>>>,
    directions: Entity<SelectState<Vec<DirectionOption>>>,
    _direction: Subscription,
    _observe: Subscription,
}
pub(super) fn open_sync(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) || !can_browse(models.read(cx)) {
        return;
    }
    models.update(cx, |state, _| state.open_sync_dialog());
    let state = models.read(cx);
    let direction = state.sync.sync_direction;
    let labels = [SyncDirection::Upload, SyncDirection::Download]
        .map(|value| DirectionOption {
            value,
            label: sync_direction_label(state, value).into(),
        })
        .to_vec();
    let directions = cx.new(|cx| {
        SelectState::new(
            labels,
            Some(IndexPath::new(usize::from(
                direction == SyncDirection::Download,
            ))),
            window,
            cx,
        )
    });
    let view = cx.new(|cx| {
        let _direction = cx.subscribe(
            &directions,
            |this: &mut SyncDialog, _, event: &SelectEvent<Vec<DirectionOption>>, cx| {
                if let SelectEvent::Confirm(Some(direction)) = event {
                    this.models.update(cx, |state, cx| {
                        if state.sync.sync_phase == SyncUiPhase::Configure {
                            state.sync.sync_direction = *direction;
                            cx.notify();
                        }
                    });
                }
            },
        );
        SyncDialog {
            models: models.clone(),
            results: None,
            directions,
            _direction,
            _observe: cx.observe(models, |_, _, cx| cx.notify()),
        }
    });
    let model = models.clone();
    let weak = view.downgrade();
    let title = models.read(cx).strings().sync_title;
    window.open_dialog(cx, move |dialog, _, _| {
        let model = model.clone();
        let close = model.clone();
        dialog
            .centered()
            .title(title)
            .width(px(690.0))
            .overlay_closable(false)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                if sync_active(model.read(cx)) {
                    return false;
                }
                model.update(cx, |state, _| state.clear_folder_check());
                true
            })
            .on_close(move |_, _, cx| close.update(cx, |state, _| state.clear_folder_check()))
            .child(view.clone())
    });
    validate_local(models, weak, window, cx);
}

fn sync_direction_label(state: &Models, direction: SyncDirection) -> String {
    let strings = state.strings();
    state.sync_device_text(match direction {
        SyncDirection::Upload => strings.sync_upload_direction,
        SyncDirection::Download => strings.sync_download_direction,
    })
}

fn sync_active(state: &Models) -> bool {
    matches!(
        state.sync.sync_phase,
        SyncUiPhase::Comparing { .. } | SyncUiPhase::Transferring { .. }
    )
}

impl Render for SyncDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = self.models.read(cx).sync.sync_phase;
        if phase == SyncUiPhase::Results && self.results.is_none() {
            let models = self.models.clone();
            self.results = Some(cx.new(|cx| {
                TableState::new(
                    SyncResults {
                        models,
                        path_width: px(0.),
                    },
                    window,
                    cx,
                )
                .row_selectable(false)
                .col_selectable(false)
                .cell_selectable(false)
                .col_movable(false)
                .col_resizable(true)
            }));
        } else if phase == SyncUiPhase::Configure {
            self.results = None;
        }
        let state = self.models.read(cx);
        let s = state.strings();
        let sync = &state.sync;
        let mut body = v_flex().gap_3().min_w_0();
        if let Some(error) = &sync.sync_error {
            body = body.child(div().text_color(cx.theme().danger).child(error.clone()));
        }
        match sync.sync_phase {
            SyncUiPhase::Configure => {
                let name = state
                    .session
                    .apps
                    .iter()
                    .find(|app| state.session.selected_bundle.as_deref() == Some(&app.bundle_id))
                    .map(|app| app.display_name.clone())
                    .unwrap_or_default();
                let local = sync
                    .sync_local_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| s.sync_local_not_set.to_owned());
                let ios = sync.sync_ios_path.clone();
                let choose_local = cx.entity().downgrade();
                let choose_ios = self.models.clone();
                let compare = self.models.clone();
                let run = self.models.clone();
                let valid = sync.local_valid && sync.ios_valid && state.connected_udid().is_some();
                let fields = [
                    (s.sync_app.to_owned(), name, None),
                    (
                        s.sync_local.to_owned(),
                        local.clone(),
                        Some(
                            Button::new("local")
                                .label(s.sync_pick_local)
                                .tooltip(local)
                                .on_click(move |_, w, cx| pick_local(choose_local.clone(), w, cx)),
                        ),
                    ),
                    (
                        state.sync_device_text(s.sync_ios),
                        ios.clone(),
                        Some(
                            Button::new("iphone")
                                .label(state.sync_device_text(s.sync_pick_ios))
                                .tooltip(ios)
                                .disabled(state.connected_udid().is_none())
                                .on_click(move |_, w, cx| open_iphone(&choose_ios, w, cx)),
                        ),
                    ),
                ];
                let labels_width = px(116.0);
                let buttons_width = if window.viewport_size().width < px(570.0) {
                    px(176.0)
                } else {
                    px(200.0)
                };
                for (index, (label, value, action)) in fields.into_iter().enumerate() {
                    body = body.child(
                        h_flex()
                            .gap_2()
                            .child(div().w(labels_width).flex_shrink_0().child(label))
                            .child(
                                div()
                                    .id(("sync-path", index))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .tooltip({
                                        let value = value.clone();
                                        move |_, cx| cx.new(|_| Tooltip::new(value.clone())).into()
                                    })
                                    .child(value),
                            )
                            .child(
                                div()
                                    .w(buttons_width)
                                    .flex_shrink_0()
                                    .children(action.map(|button| button.w_full())),
                            ),
                    );
                }
                let cancel = self.models.clone();
                body = body.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .w(labels_width)
                                .flex_shrink_0()
                                .child(s.sync_direction),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Select::new(&self.directions)),
                        )
                        .child(div().w(buttons_width).flex_shrink_0()),
                );
                if !sync.local_valid {
                    body = body.child(div().text_color(cx.theme().danger).child(
                        if sync.sync_local_path.is_some() {
                            s.sync_local_missing
                        } else {
                            s.sync_local_not_set
                        },
                    ));
                }
                body = body.child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("cancel").label(s.btn_cancel).on_click(
                            move |_, w, cx| {
                                cancel.update(cx, |state, _| state.clear_folder_check());
                                w.close_dialog(cx);
                            },
                        ))
                        .child(
                            Button::new("compare")
                                .label(s.sync_compare)
                                .disabled(!valid)
                                .on_click(move |_, _, cx| {
                                    compare.update(cx, |state, cx| {
                                        state.check_sync_folder(FolderCheckAction::Compare(false));
                                        state.refresh_views(cx);
                                    })
                                }),
                        )
                        .child(
                            Button::new("sync")
                                .primary()
                                .label(s.sync_run)
                                .disabled(!valid)
                                .on_click(move |_, _, cx| {
                                    run.update(cx, |state, cx| {
                                        state.check_sync_folder(FolderCheckAction::Compare(true));
                                        state.refresh_views(cx);
                                    })
                                }),
                        ),
                );
            }
            SyncUiPhase::Comparing { .. } | SyncUiPhase::Transferring { .. } => {
                let (stage, _, _) = sync
                    .sync_progress
                    .unwrap_or((SyncStage::ScanningLocal, 0, 0));
                let label = match stage {
                    SyncStage::ScanningLocal => s.sync_scanning_local.to_owned(),
                    SyncStage::ScanningIphone => state.sync_device_text(s.sync_scanning_ios),
                    SyncStage::Comparing => s.sync_comparing.to_owned(),
                    SyncStage::Transferring => s.sync_transferring.to_owned(),
                };
                let cancel = sync.sync_cancel.clone();
                body = body
                    .child(
                        h_flex()
                            .gap_2()
                            .child(gpui_kit::component::spinner::Spinner::new())
                            .child(label),
                    )
                    .when_some(sync.sync_progress, |body, (stage, done, total)| {
                        if matches!(stage, SyncStage::ScanningLocal | SyncStage::ScanningIphone) {
                            body.child(s.sync_scanned_count.replace("{count}", &done.to_string()))
                        } else if total > 0 {
                            let percent = (100.0 * done as f32 / total as f32).min(100.);
                            body.child(Progress::new("sync-progress").value(percent))
                                .child(format!("{done} / {total} ({percent:.0}%)"))
                        } else {
                            body.child(done.to_string())
                        }
                    })
                    .child(
                        h_flex().justify_end().child(
                            Button::new("cancel")
                                .label(s.btn_cancel)
                                .on_click(move |_, _, _| {
                                    if let Some(cancel) = &cancel {
                                        cancel.store(true, Ordering::Relaxed);
                                    }
                                }),
                        ),
                    );
            }
            SyncUiPhase::Results => {
                if let Some(plan) = &sync.sync_comparison {
                    let counts = plan.counts;
                    let can_sync = plan.can_sync() && plan.has_sync_actions();
                    let run_label = format!("{} ({})", s.sync_run, plan.transfer_count());
                    body = body
                        .child(format!(
                            "{}　{}",
                            s.sync_direction,
                            sync_direction_label(state, plan.direction)
                        ))
                        .child(format!(
                            "{} {} · {} {} · {} {} · {} {} · {} {}",
                            s.sync_identical,
                            counts.identical,
                            s.sync_different,
                            counts.different,
                            s.sync_local_only,
                            counts.local_only,
                            state.sync_device_text(s.sync_iphone_only),
                            counts.iphone_only,
                            s.sync_error,
                            counts.errors
                        ))
                        .children(self.results.iter().map(|table| {
                            let measure = table.clone();
                            let horizontal_scroll = table.read(cx).horizontal_scroll_handle.clone();
                            v_flex()
                                .relative()
                                .w_full()
                                .h(px(245.))
                                .child(
                                    div().w_full().flex_1().min_h_0().child(
                                        DataTable::new(table).scrollbar_visible(true, false),
                                    ),
                                )
                                // The built-in horizontal bar overlays the last row.
                                .child(
                                    div()
                                        .relative()
                                        .w_full()
                                        .h(Scrollbar::width())
                                        .flex_none()
                                        .child(
                                            Scrollbar::horizontal(&horizontal_scroll)
                                                .viewport_from_layout(),
                                        ),
                                )
                                .child(
                                    canvas(
                                        move |bounds, window, cx| {
                                            if measure.read(cx).delegate().path_width == px(0.) {
                                                let width = (bounds.size.width
                                                    - px(270.)
                                                    - Scrollbar::width()
                                                    - px(1.))
                                                .max(px(120.));
                                                let table = measure.clone();
                                                window.defer(cx, move |_, cx| {
                                                    table.update(cx, |state, cx| {
                                                        if state.delegate().path_width == px(0.) {
                                                            state.delegate_mut().path_width = width;
                                                            state.refresh(cx);
                                                            cx.notify();
                                                        }
                                                    });
                                                });
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .size_full(),
                                )
                        }));
                    let run = self.models.clone();
                    let back = self.models.clone();
                    let view = cx.entity().downgrade();
                    body = body.child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(Button::new("back").label(s.sync_back).on_click(
                                move |_, window, cx| {
                                    let returned = back.update(cx, |state, cx| {
                                        let returned = state.back_to_sync_configuration();
                                        cx.notify();
                                        returned
                                    });
                                    if returned {
                                        validate_local(&back, view.clone(), window, cx);
                                    }
                                },
                            ))
                            .child(
                                Button::new("run")
                                    .primary()
                                    .label(run_label)
                                    .disabled(!can_sync || !sync.ios_valid)
                                    .on_click(move |_, _, cx| {
                                        run.update(cx, |state, cx| {
                                            state.check_sync_folder(FolderCheckAction::Run);
                                            state.refresh_views(cx);
                                        })
                                    }),
                            ),
                    );
                }
            }
            SyncUiPhase::Complete => {
                if let Some(summary) = sync.sync_summary {
                    if !summary.cancelled && summary.failed == 0 {
                        body = body.child(s.sync_summary_title);
                    }
                    if summary.cancelled {
                        body = body.child(s.sync_cancelled);
                    } else if sync.sync_error.is_none()
                        && sync.sync_comparison.as_ref().is_some_and(|plan| {
                            plan.rows.iter().all(|row| row.action == SyncAction::Keep)
                        })
                    {
                        body = body.child(s.sync_no_changes);
                    }
                    for (label, count) in [
                        (s.sync_transferred, summary.transferred),
                        (s.sync_verified, summary.verified),
                        (s.sync_skipped, summary.skipped),
                        (s.sync_failed, summary.failed),
                    ] {
                        body = body.child(
                            h_flex()
                                .gap_3()
                                .child(div().w(px(150.)).child(label))
                                .child(count.to_string()),
                        );
                    }
                }
                body = body.child(h_flex().justify_end().child(close_button(s.sync_close)));
            }
        }
        body
    }
}

fn close_button(label: &'static str) -> Button {
    Button::new("close")
        .label(label)
        .on_click(|_, w, cx| w.close_dialog(cx))
}

fn pick_local(view: WeakEntity<SyncDialog>, window: &mut Window, cx: &mut App) {
    let Some(dialog) = view.upgrade() else {
        return;
    };
    let title = dialog.read(cx).models.read(cx).strings().sync_pick_local;
    let picker = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_parent(window);
    window
        .spawn(cx, async move |cx| {
            let Some(folder) = picker.pick_folder().await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                let Some(dialog) = view.upgrade() else {
                    return;
                };
                let models = dialog.read(cx).models.clone();
                models.update(cx, |state, cx| {
                    if state.sync.sync_phase != SyncUiPhase::Configure {
                        return;
                    }
                    state.sync.sync_local_path = Some(folder.path().to_path_buf());
                    state.sync.local_valid = false;
                    cx.notify();
                });
                validate_local(&models, view, window, cx);
            });
        })
        .detach();
}

fn validate_local(
    models: &Entity<Models>,
    view: WeakEntity<SyncDialog>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(path) = models.read(cx).sync.sync_local_path.clone() else {
        return;
    };
    let candidate = path.clone();
    let check = cx
        .background_executor()
        .spawn(async move { candidate.is_dir() });
    let models = models.clone();
    window
        .spawn(cx, async move |cx| {
            let valid = check.await;
            let _ = cx.update(|_, cx| {
                if view.upgrade().is_none() {
                    return;
                }
                models.update(cx, |state, cx| {
                    if state.sync.sync_local_path.as_ref() == Some(&path) {
                        state.sync.local_valid = valid;
                        cx.notify();
                    }
                });
            });
        })
        .detach();
}

const PICKER_ROOT: &str = "/Documents";

struct IphoneFolderDialog {
    models: Entity<Models>,
    active: std::rc::Rc<std::cell::Cell<bool>>,
    tree: Entity<TreeState>,
    expanded: std::collections::BTreeSet<String>,
    generation: u64,
    bundle: Option<String>,
    restore: Option<String>,
    missing: bool,
    _subscriptions: Vec<Subscription>,
}

impl IphoneFolderDialog {
    fn item(&self, path: &str, state: &Models) -> TreeItem {
        let item = TreeItem::new(
            path.to_owned(),
            path.rsplit('/').next().unwrap_or(path).to_owned(),
        )
        .expanded(self.expanded.contains(path));
        match state.sync.picker_branches.get(path) {
            Some(Ok(children)) => {
                item.children(children.iter().map(|child| self.item(child, state)))
            }
            branch => item.child(
                TreeItem::new(
                    format!("pending:{path}"),
                    match branch {
                        Some(Err(error)) => error.clone(),
                        _ => state.strings().sync_loading_folders.to_owned(),
                    },
                )
                .disabled(true),
            ),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.active.get() {
            return;
        }
        let state = self.models.read(cx);
        if state.session.generation != self.generation || state.selected_bundle_id() != self.bundle
        {
            self.tree
                .update(cx, |tree, cx| tree.set_items(Vec::new(), cx));
            cx.notify();
            return;
        }
        let mut selection = self
            .tree
            .read(cx)
            .selected_item()
            .map(|item| item.id.clone());
        let mut restored = false;
        if selection.is_some() {
            self.restore = None;
        }
        if let Some(target) = self.restore.clone() {
            let mut path = PICKER_ROOT.to_owned();
            while path != target {
                self.expanded.insert(path.clone());
                let Some(branch) = state.sync.picker_branches.get(&path) else {
                    break;
                };
                let next = branch.as_ref().ok().and_then(|children| {
                    children.iter().find(|child| {
                        target == **child
                            || target
                                .strip_prefix(child.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                });
                let Some(next) = next else {
                    self.restore = None;
                    self.missing = branch.is_ok();
                    break;
                };
                path.clone_from(next);
            }
            if path == target {
                selection = Some(target.into());
                restored = true;
                self.restore = None;
            }
        }
        let request = self
            .expanded
            .iter()
            .find(|path| !state.sync.picker_branches.contains_key(*path))
            .cloned();
        let item = self.item(PICKER_ROOT, state);
        let idle = state.sync.picker_path.is_none() && state.selected_bundle_id().is_some();
        self.tree.update(cx, |tree, cx| {
            tree.set_items(vec![item], cx);
            let index = selection.as_ref().and_then(|id| tree.index_of(id));
            tree.set_selected_index(index, cx);
            if restored && let Some(index) = index {
                tree.scroll_to_item(index, ScrollStrategy::Nearest);
            }
        });
        if idle && let Some(path) = request {
            self.models.update(cx, |state, cx| {
                state.request_sync_folders(path);
                cx.notify();
            });
        }
        cx.notify();
    }
}

fn open_iphone(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    let state = models.read(cx);
    let title = state.sync_device_text(state.strings().sync_folder_picker);
    let model = models.clone();
    let active = std::rc::Rc::new(std::cell::Cell::new(true));
    let tree = cx.new(|cx| TreeState::new(cx));
    let view = cx.new(|cx: &mut Context<IphoneFolderDialog>| IphoneFolderDialog {
        models: models.clone(),
        active: active.clone(),
        tree: tree.clone(),
        generation: models.read(cx).session.generation,
        bundle: models.read(cx).selected_bundle_id(),
        expanded: [PICKER_ROOT.to_owned()].into_iter().collect(),
        restore: Some(models.read(cx).sync.sync_ios_path.clone()),
        missing: false,
        _subscriptions: vec![
            cx.observe(models, |this, _, cx| this.refresh(cx)),
            cx.observe(&tree, |_, _, cx| cx.notify()),
            cx.subscribe(&tree, |this, _, event: &TreeEvent, cx| {
                if !this.active.get() {
                    return;
                }
                this.restore = None;
                this.missing = false;
                match event {
                    TreeEvent::Expanded(id) => {
                        this.expanded.insert(id.to_string());
                        this.models.update(cx, |state, _| {
                            if matches!(state.sync.picker_branches.get(id.as_str()), Some(Err(_))) {
                                state.sync.picker_branches.remove(id.as_str());
                            }
                        });
                    }
                    TreeEvent::Collapsed(id) => {
                        this.expanded.remove(id.as_str());
                    }
                }
                this.refresh(cx);
            }),
        ],
    });
    view.update(cx, |view, cx| view.refresh(cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let model = model.clone();
        let active = active.clone();
        dialog
            .centered()
            .title(title.clone())
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .width(px(570.0))
            .on_close(move |_, _, cx| {
                active.set(false);
                model.update(cx, |state, _| state.clear_folder_picker());
            })
            .child(view.clone())
    });
}

impl Render for IphoneFolderDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.models.read(cx);
        let s = state.strings();
        let path = self
            .tree
            .read(cx)
            .selected_item()
            .filter(|item| !item.is_disabled())
            .map(|item| item.id.to_string());
        let valid = path.as_ref().is_some_and(|path| {
            state.selected_bundle_id().is_some()
                && (path != PICKER_ROOT
                    || matches!(state.sync.picker_branches.get(PICKER_ROOT), Some(Ok(_))))
        });
        let current = path
            .as_deref()
            .or(self.restore.as_deref())
            .unwrap_or(&state.sync.sync_ios_path);
        let use_folder = self.models.clone();
        let generation = self.generation;
        let bundle = self.bundle.clone();
        let cancel = self.models.clone();
        let cancel_active = self.active.clone();
        let confirm_active = self.active.clone();
        v_flex()
            .gap_2()
            .child(div().truncate().child(current.to_owned()))
            .when(self.missing && path.is_none(), |view| {
                view.child(
                    div()
                        .text_color(cx.theme().danger)
                        .child(s.sync_picker_missing),
                )
            })
            .child(
                div()
                    .h(px(220.))
                    .child(Tree::new(&self.tree, |ix, entry, _, _, _| {
                        ListItem::new(ix).child(
                            h_flex()
                                .gap_2()
                                .pl(px(16. * entry.depth() as f32))
                                .child(div().size(px(16.)).flex_none().when(
                                    entry.is_folder(),
                                    |slot| {
                                        slot.child(
                                            Icon::new(if entry.is_expanded() {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .with_size(Size::Medium),
                                        )
                                    },
                                ))
                                .when(!entry.is_disabled(), |row| {
                                    row.child(Icon::new(IconName::Folder))
                                })
                                .child(div().truncate().child(entry.item().label.clone())),
                        )
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("cancel").label(s.btn_cancel).on_click(
                        move |_, window, cx| {
                            cancel_active.set(false);
                            cancel.update(cx, |state, _| state.clear_folder_picker());
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("use")
                            .primary()
                            .label(s.sync_current_folder)
                            .disabled(!valid)
                            .on_click(move |_, window, cx| {
                                if let Some(path) = &path {
                                    confirm_active.set(false);
                                    use_folder.update(cx, |state, cx| {
                                        if state.session.generation != generation
                                            || state.selected_bundle_id() != bundle
                                        {
                                            return;
                                        }
                                        state.sync.sync_ios_path.clone_from(path);
                                        state.clear_folder_check();
                                        state.check_sync_folder(FolderCheckAction::Validate);
                                        state.clear_folder_picker();
                                        cx.notify();
                                    });
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
    }
}
