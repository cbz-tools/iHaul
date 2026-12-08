use super::{
    dialogs,
    helpers::{entry_kind, format_size},
    models::Models,
    types::{DeviceStatus, FileLoadState, SortColumn},
};
use crate::worker::DeviceCommand;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, Size, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
    scroll::Scrollbar,
    separator::Separator,
    spinner::Spinner,
    table::{Column, DataTable, TableDelegate, TableState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder, *};
use std::path::PathBuf;

pub(super) struct FileBrowser {
    models: Entity<Models>,
    filter: Entity<InputState>,
    filter_locale: crate::i18n::Lang,
    table: Entity<TableState<Files>>,
    focus: FocusHandle,
    _filter_subscription: Subscription,
    _model_subscription: Subscription,
}

impl FileBrowser {
    pub(super) fn new(models: Entity<Models>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let table = cx.new(|cx| {
            TableState::new(
                Files {
                    models: models.clone(),
                    focus: focus.clone(),
                    pane_width: px(0.),
                    widths: [px(290.), px(84.), px(95.), px(152.)],
                },
                window,
                cx,
            )
            .row_selectable(false)
        });
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(models.read(cx).strings().filter_hint)
        });
        let _filter_subscription = cx.subscribe(&filter, |this, filter, event, cx| {
            if matches!(event, InputEvent::Change) {
                let value = filter.read(cx).value().to_string();
                this.models.update(cx, |state, _| {
                    state.browser.filter_text = value;
                    state.rebuild_display();
                });
                cx.notify();
            }
        });
        let _model_subscription =
            cx.observe_in(&models, window, |this: &mut Self, models, window, cx| {
                let model = models.read(cx);
                let filter_text = model.browser.filter_text.clone();
                let placeholder = model.strings().filter_hint;
                let locale_changed = this.filter_locale != model.settings.lang;
                this.filter_locale = model.settings.lang;
                let input = this.filter.read(cx);
                if input.value().as_str() != filter_text || locale_changed {
                    this.filter.update(cx, |input, cx| {
                        if input.value().as_str() != filter_text {
                            input.set_value(filter_text, window, cx);
                        }
                        if locale_changed {
                            input.set_placeholder(placeholder, window, cx);
                        }
                    });
                }
            });
        Self {
            filter_locale: models.read(cx).settings.lang,
            models,
            filter,
            table,
            focus,
            _filter_subscription,
            _model_subscription,
        }
    }

    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            cx.stop_propagation();
            return;
        }
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let key = stroke.key.to_ascii_lowercase();
        if modifiers.control && key == "f" && can_browse(self.models.read(cx)) {
            self.filter.read(cx).focus_handle(cx).focus(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.filter.read(cx).focus_handle(cx).is_focused(window)
            || !can_browse(self.models.read(cx))
        {
            return;
        }
        let handled = match (
            modifiers.control,
            modifiers.alt,
            modifiers.shift,
            key.as_str(),
        ) {
            (true, false, _, "v") => {
                paste(&self.models, window, cx);
                true
            }
            (true, false, true, "n") => {
                dialogs::open_new_folder(&self.models, window, cx);
                true
            }
            (_, false, _, "delete") => {
                dialogs::open_delete(&self.models, window, cx);
                true
            }
            (_, false, _, "f2") => {
                dialogs::open_rename(&self.models, window, cx);
                true
            }
            (true, false, _, "a") => {
                self.models.update(cx, |state, _| {
                    state.browser.selected_files = state
                        .browser
                        .display_indices
                        .iter()
                        .map(|&i| state.browser.files[i].name.clone())
                        .collect();
                });
                cx.notify();
                true
            }
            (_, true, _, "left" | "arrowleft") => {
                navigate(&self.models, Models::navigate_back, cx);
                true
            }
            (_, true, _, "right" | "arrowright") => {
                navigate(&self.models, Models::navigate_forward, cx);
                true
            }
            (_, true, _, "up" | "arrowup") => {
                navigate(&self.models, Models::navigate_up, cx);
                true
            }
            (_, false, shift, key @ ("up" | "arrowup" | "down" | "arrowdown")) => {
                let target = self.models.update(cx, |state, _| {
                    let visible = &state.browser.display_indices;
                    if visible.is_empty() {
                        return None;
                    }
                    let old = state.browser.cursor_file.as_ref().and_then(|cursor| {
                        visible
                            .iter()
                            .position(|&index| state.browser.files[index].name == *cursor)
                    });
                    let target = old.map_or(0, |i| {
                        if matches!(key, "up" | "arrowup") {
                            i.saturating_sub(1)
                        } else {
                            (i + 1).min(visible.len() - 1)
                        }
                    });
                    if shift {
                        if state.browser.anchor_file.is_none() {
                            state.browser.anchor_file =
                                Some(state.browser.files[visible[target]].name.clone());
                        }
                        select_row(state, target, false, true);
                    } else {
                        let name = state.browser.files[visible[target]].name.clone();
                        state.browser.selected_files.clear();
                        state.browser.selected_files.insert(name.clone());
                        state.browser.anchor_file = Some(name.clone());
                        state.browser.cursor_file = Some(name);
                    }
                    Some(target)
                });
                if let Some(target) = target {
                    self.table
                        .update(cx, |table, cx| table.scroll_to_row(target, cx));
                }
                cx.notify();
                true
            }
            (_, false, _, "enter") => {
                self.models.update(cx, |state, cx| {
                    if state.browser.selected_files.len() == 1
                        && let Some(folder) = state.browser.files.iter().find(|entry| {
                            entry.is_dir && state.browser.selected_files.contains(&entry.name)
                        })
                    {
                        state
                            .navigate_to(format!("{}/{}", state.browser.current_path, folder.name));
                        state.rebuild_display();
                        state.refresh_views(cx);
                    }
                });
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }
}

impl Render for FileBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.models.read(cx);
        let s = model.strings();
        if !matches!(&model.session.device_status, DeviceStatus::Connected { .. }) {
            return div().size_full().into_any_element();
        }
        let Some(app) = model
            .session
            .apps
            .iter()
            .find(|app| Some(&app.bundle_id) == model.session.selected_bundle.as_ref())
        else {
            if model.session.apps.is_empty() {
                return div().size_full().into_any_element();
            }
            return h_flex()
                .size_full()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .child(s.select_app)
                .into_any_element();
        };
        let available = can_browse(model);
        let selected = !model.browser.selected_files.is_empty();
        let rename =
            model.browser.selected_files.len() == 1
                && !model.browser.files.iter().any(|entry| {
                    entry.is_dir && model.browser.selected_files.contains(&entry.name)
                });

        let back = self.models.clone();
        let forward = self.models.clone();
        let up = self.models.clone();
        let upload = self.models.clone();
        let export_model = self.models.clone();
        let paste_model = self.models.clone();
        let delete = self.models.clone();
        let rename_model = self.models.clone();
        let folder = self.models.clone();
        let sync = self.models.clone();
        let empty_menu = self.models.clone();
        let dropped = self.models.clone();
        let mouse_back = self.models.clone();
        let mouse_forward = self.models.clone();
        let clear_selection = self.models.clone();
        let empty_table = self.table.clone();
        let empty_focus = self.focus.clone();
        let mut address = h_flex().flex_1().min_w_0().overflow_hidden().gap_1().child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(app.display_name.clone()),
        );
        let mut path = String::new();
        let mut segments = model
            .browser
            .current_path
            .split('/')
            .filter(|part| !part.is_empty())
            .peekable();
        while let Some(segment) = segments.next() {
            path.push('/');
            path.push_str(segment);
            address = address.child(Icon::new(IconName::ChevronRight).small());
            if segments.peek().is_some() {
                let models = self.models.clone();
                let target = path.clone();
                address = address.child(
                    Button::new(SharedString::from(path.clone()))
                        .small()
                        .link()
                        .label(segment.to_owned())
                        .disabled(!available)
                        .on_click(move |_, _, cx| {
                            navigate(&models, |state| state.navigate_to(target.clone()), cx)
                        }),
                );
            } else {
                address = address.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(segment.to_owned()),
                );
            }
        }
        let nav = h_flex()
            .gap_1()
            .w_full()
            .child(
                Button::new("back")
                    .with_size(Size::Medium)
                    .icon(Icon::new(IconName::ArrowLeft))
                    .tooltip(s.tip_back)
                    .disabled(!available || model.browser.back_stack.is_empty())
                    .on_click(move |_, _, cx| navigate(&back, Models::navigate_back, cx)),
            )
            .child(
                Button::new("forward")
                    .with_size(Size::Medium)
                    .icon(Icon::new(IconName::ArrowRight))
                    .tooltip(s.tip_forward)
                    .disabled(!available || model.browser.forward_stack.is_empty())
                    .on_click(move |_, _, cx| navigate(&forward, Models::navigate_forward, cx)),
            )
            .child(
                Button::new("up")
                    .with_size(Size::Medium)
                    .icon(Icon::new(IconName::ArrowUp))
                    .tooltip(s.tip_up)
                    .disabled(!available || model.browser.current_path == "/Documents")
                    .on_click(move |_, _, cx| navigate(&up, Models::navigate_up, cx)),
            )
            .child(address);
        let command = |id, icon, label, tip, enabled: bool| {
            Button::new(id)
                .large()
                .ghost()
                .icon(Icon::new(icon))
                .accessibility_label(label)
                .tooltip(tip)
                .disabled(!enabled)
        };
        let commands = h_flex()
            .flex_wrap()
            .gap_1()
            .w_full()
            .child(
                command(
                    "upload",
                    IconName::Upload,
                    s.lbl_upload,
                    s.tip_upload,
                    available,
                )
                .on_click(move |_, w, cx| choose_upload(&upload, w, cx)),
            )
            .child(
                command(
                    "export",
                    IconName::Download,
                    s.lbl_export,
                    s.tip_export,
                    available && selected,
                )
                .on_click(move |_, w, cx| export(&export_model, w, cx)),
            )
            .child(
                command(
                    "sync",
                    IconName::ArrowLeftRight,
                    s.lbl_sync,
                    s.tip_sync,
                    available,
                )
                .on_click(move |_, w, cx| dialogs::open_sync(&sync, w, cx)),
            )
            .child(
                command(
                    "new-folder",
                    IconName::FolderPlus,
                    s.lbl_new_folder,
                    s.tip_new_folder,
                    available,
                )
                .on_click(move |_, w, cx| dialogs::open_new_folder(&folder, w, cx)),
            )
            .child(
                command(
                    "paste",
                    IconName::ClipboardPaste,
                    s.lbl_paste,
                    s.tip_paste,
                    available,
                )
                .on_click(move |_, w, cx| paste(&paste_model, w, cx)),
            )
            .child(Separator::vertical())
            .child(
                command(
                    "rename",
                    IconName::FilePenLine,
                    s.lbl_rename,
                    s.tip_rename,
                    available && rename,
                )
                .on_click(move |_, w, cx| dialogs::open_rename(&rename_model, w, cx)),
            )
            .child(
                command(
                    "delete",
                    IconName::Trash,
                    s.lbl_delete,
                    s.tip_delete,
                    available && selected,
                )
                .on_click(move |_, w, cx| dialogs::open_delete(&delete, w, cx)),
            )
            .when_some(
                model
                    .transfer
                    .transfer_cancel
                    .clone()
                    .filter(|_| model.has_active_transfers()),
                |bar, cancel| {
                    bar.child(Separator::vertical()).child(
                        command(
                            "cancel-transfer",
                            IconName::CircleX,
                            s.lbl_cancel,
                            s.tip_cancel,
                            true,
                        )
                        .on_click(move |_, window, cx| {
                            if !window.has_active_dialog(cx) {
                                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }),
                    )
                },
            );
        let status = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                h_flex()
                    .flex_1()
                    .gap_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .when_some(model.current_op_label(s), |row, label| {
                        row.child(Spinner::new()).child(label)
                    }),
            )
            .child(
                h_flex()
                    .max_w_full()
                    .min_w_0()
                    .ml_auto()
                    .overflow_hidden()
                    .gap_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .when(selected, |row| {
                        row.child(div().flex_shrink_0().text_color(cx.theme().primary).child(
                            format!(
                                "{}{}",
                                model.browser.selected_files.len(),
                                s.selected_suffix
                            ),
                        ))
                    })
                    .child(div().flex_shrink_0().child(format!(
                        "{}{}",
                        model.browser.files.len(),
                        s.items_unit
                    )))
                    .child(
                        div().w(px(270.)).min_w_0().overflow_hidden().child(
                            Input::new(&self.filter)
                                .small()
                                .prefix(Icon::new(IconName::Search).small())
                                .cleanable(true),
                        ),
                    ),
            );
        v_flex()
            .id("file-browser")
            .size_full()
            .min_h_0()
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                move |_, window, cx| {
                    if !window.has_active_dialog(cx) {
                        navigate(&mouse_back, Models::navigate_back, cx);
                    }
                },
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                move |_, window, cx| {
                    if !window.has_active_dialog(cx) {
                        navigate(&mouse_forward, Models::navigate_forward, cx);
                    }
                },
            )
            .on_drop(move |paths: &ExternalPaths, window, cx| {
                if !window.has_active_dialog(cx) {
                    submit_upload(&dropped, paths.paths().to_vec(), cx);
                }
            })
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .child(nav)
                    .child(commands)
                    .child(Separator::horizontal().w_full().h(px(1.)))
                    .child(status),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("file-table")
                            .relative()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                                if window.has_active_dialog(cx)
                                    || event.modifiers.control
                                    || event.modifiers.shift
                                    || clear_selection.read(cx).browser.display_indices.is_empty()
                                    || !can_browse(clear_selection.read(cx))
                                {
                                    return;
                                }
                                let in_empty_area = {
                                    let table = empty_table.read(cx);
                                    let vertical = table.vertical_scroll_handle.0.borrow();
                                    let body_bounds = vertical.base_handle.bounds();
                                    let vertical_scrollable =
                                        vertical.base_handle.max_offset().y > px(0.);
                                    body_bounds.size.width > px(0.)
                                        && body_bounds.size.height > px(0.)
                                        && body_bounds.contains(&event.position)
                                        && !(vertical_scrollable
                                            && event.position.x
                                                >= body_bounds.origin.x + body_bounds.size.width
                                                    - Scrollbar::width())
                                };
                                if !in_empty_area {
                                    return;
                                }
                                empty_focus.focus(window, cx);
                                clear_selection.update(cx, |state, cx| {
                                    if !can_browse(state) {
                                        return;
                                    }
                                    state.browser.selected_files.clear();
                                    state.browser.anchor_file = None;
                                    state.browser.cursor_file = None;
                                    if let Some(views) = &state.views {
                                        App::notify(cx, views.browser);
                                    }
                                });
                            })
                            .child(fit_name_to_pane(self.table.clone()))
                            .child(DataTable::new(&self.table).scrollbar_visible(true, false))
                            .context_menu(move |menu, _, cx| {
                                if !can_browse(empty_menu.read(cx)) {
                                    return menu;
                                }
                                let models = empty_menu.clone();
                                menu.item(PopupMenuItem::new(s.ctx_new_folder).on_click(
                                    move |_, w, cx| dialogs::open_new_folder(&models, w, cx),
                                ))
                            }),
                    )
                    // Reserve a fixed strip so showing the bar never overlays or shifts the last row.
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(Scrollbar::width())
                            .flex_none()
                            .child(
                                Scrollbar::horizontal(
                                    &self.table.read(cx).horizontal_scroll_handle,
                                )
                                .viewport_from_layout(),
                            ),
                    ),
            )
            .into_any_element()
    }
}

struct Files {
    models: Entity<Models>,
    focus: FocusHandle,
    pane_width: Pixels,
    widths: [Pixels; 4],
}

// Measure the table host without drawing. The native resize handles continue
// to own manual widths; a pane resize assigns the remaining space to Name.
fn fit_name_to_pane(table: Entity<TableState<Files>>) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let width = bounds.size.width;
            if width <= px(0.) || table.read(cx).delegate().pane_width == width {
                return;
            }
            window.defer(cx, move |_, cx| {
                table.update(cx, |table, cx| {
                    if table.delegate().pane_width == width {
                        return;
                    }
                    let mut widths = table.delegate().widths;
                    for (col, current) in widths.iter_mut().enumerate().skip(1) {
                        *current = table.col_width(col).unwrap_or(*current);
                    }
                    widths[0] = (width - widths[1] - widths[2] - widths[3]).max(px(120.));
                    let files = table.delegate_mut();
                    files.pane_width = width;
                    files.widths = widths;
                    table.refresh(cx);
                    cx.notify();
                });
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}
const COLUMNS: [SortColumn; 4] = [
    SortColumn::Name,
    SortColumn::Kind,
    SortColumn::Size,
    SortColumn::Modified,
];

impl TableDelegate for Files {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, cx: &App) -> usize {
        self.models.read(cx).browser.display_indices.len()
    }

    fn column(&self, col: usize, cx: &App) -> Column {
        let s = self.models.read(cx).strings();
        let (key, label) = [
            ("name", s.col_name),
            ("kind", s.col_kind),
            ("size", s.col_size),
            ("modified", s.col_modified),
        ][col];
        let column = Column::new(key, label)
            .resizable(true)
            .width(self.widths[col]);
        if col == 2 {
            column.text_right()
        } else {
            column
        }
    }

    fn render_th(
        &mut self,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let state = self.models.read(cx);
        let s = state.strings();
        let active = state.browser.sort_column == COLUMNS[col];
        let icon = match (active, state.browser.sort_ascending) {
            (true, true) => IconName::SortAscending,
            (true, false) => IconName::SortDescending,
            (false, _) => IconName::ChevronsUpDown,
        };
        let models = self.models.clone();
        // DataTable applies the same padding to body and header cells.
        // Extend the header hit area into that padding without changing body layout.
        let padding = Size::Medium.table_cell_padding();
        div().relative().size_full().child(
            h_flex()
                .id(("sort-header", col))
                .absolute()
                .left(-padding.left)
                .right(-padding.right)
                .top(-padding.top)
                .bottom(-padding.bottom)
                .pl(padding.left)
                .pr(padding.right)
                .min_w_0()
                .gap_1()
                .cursor_pointer()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(col == 2, |header| header.text_right())
                        .child([s.col_name, s.col_kind, s.col_size, s.col_modified][col]),
                )
                .child(
                    Icon::new(icon)
                        .with_size(Size::Medium)
                        .flex_none()
                        .text_color(cx.theme().secondary_foreground),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    if cx.has_active_drag() {
                        return;
                    }
                    cx.stop_propagation();
                    models.update(cx, |state, _| {
                        state.browser.sort_ascending = state.browser.sort_column == COLUMNS[col]
                            && !state.browser.sort_ascending;
                        state.browser.sort_column = COLUMNS[col];
                        state.rebuild_display();
                    });
                    cx.notify();
                })),
        )
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let state = self.models.read(cx);
        let file = &state.browser.files[state.browser.display_indices[row]];
        let selected = state.browser.selected_files.contains(&file.name);
        let model = self.models.clone();
        let right = self.models.clone();
        let focus = self.focus.clone();
        div()
            .id(("file", row))
            .when(selected, |row| {
                let theme = cx.theme();
                // Paint selection behind the cells, above the table's hover background.
                let selection = theme
                    .tokens
                    .table
                    .opacity(1.)
                    .blend(theme.primary.opacity(0.13));
                row.relative().child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .left_0()
                        .bg(selection),
                )
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if window.has_active_dialog(cx) {
                    cx.stop_propagation();
                    return;
                }
                focus.focus(window, cx);
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                right.update(cx, |state, cx| {
                    if !can_browse(state) {
                        return;
                    }
                    let Some(&index) = state.browser.display_indices.get(row) else {
                        return;
                    };
                    if !state
                        .browser
                        .selected_files
                        .contains(&state.browser.files[index].name)
                    {
                        select_row(state, row, false, false);
                        if let Some(views) = &state.views {
                            App::notify(cx, views.browser);
                        }
                    }
                });
            })
            .on_click(move |event, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                model.update(cx, |state, cx| {
                    if !can_browse(state) {
                        return;
                    }
                    let Some(&index) = state.browser.display_indices.get(row) else {
                        return;
                    };
                    if event.click_count() >= 2 && state.browser.files[index].is_dir {
                        state.navigate_to(format!(
                            "{}/{}",
                            state.browser.current_path, state.browser.files[index].name
                        ));
                        state.rebuild_display();
                        state.refresh_views(cx);
                    } else {
                        let mods = event.modifiers();
                        select_row(state, row, mods.control, mods.shift);
                        if let Some(views) = &state.views {
                            App::notify(cx, views.browser);
                        }
                    }
                });
            })
    }

    fn context_menu(
        &mut self,
        _: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let state = self.models.read(cx);
        let s = state.strings();
        let blocked = !can_browse(state);
        let no_selection = state.browser.selected_files.is_empty();
        let no_rename =
            state.browser.selected_files.len() != 1
                || state.browser.files.iter().any(|entry| {
                    entry.is_dir && state.browser.selected_files.contains(&entry.name)
                });
        let folder = self.models.clone();
        let exp = self.models.clone();
        let rename = self.models.clone();
        let delete = self.models.clone();
        menu.item(
            PopupMenuItem::new(s.ctx_new_folder)
                .disabled(blocked)
                .on_click(move |_, w, cx| dialogs::open_new_folder(&folder, w, cx)),
        )
        .item(
            PopupMenuItem::new(s.ctx_export)
                .disabled(blocked || no_selection)
                .on_click(move |_, w, cx| export(&exp, w, cx)),
        )
        .item(
            PopupMenuItem::new(s.ctx_rename)
                .disabled(blocked || no_rename)
                .on_click(move |_, w, cx| dialogs::open_rename(&rename, w, cx)),
        )
        .item(
            PopupMenuItem::new(s.ctx_delete)
                .disabled(blocked || no_selection)
                .on_click(move |_, w, cx| dialogs::open_delete(&delete, w, cx)),
        )
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let state = self.models.read(cx);
        let entry = &state.browser.files[state.browser.display_indices[row]];
        h_flex()
            .gap_1()
            .min_w_0()
            .w_full()
            .h_full()
            .items_center()
            .when(col == 2, |cell| cell.justify_end())
            .when(col == 0, |cell| {
                let icon = if entry.is_dir {
                    IconName::Folder
                } else {
                    match entry
                        .name
                        .rsplit('.')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "zip" | "cbz" | "rar" | "cbr" | "7z" => IconName::FileArchive,
                        "mp4" | "mkv" | "avi" | "mov" | "wmv" => IconName::FilePlay,
                        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" => IconName::FileImage,
                        "mp3" | "aac" | "flac" | "ogg" | "wav" | "m4a" => IconName::FileMusic,
                        "pdf" => IconName::FileText,
                        _ => IconName::File,
                    }
                };
                cell.child(Icon::new(icon).with_size(Size::Medium))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(self.cell_label(row, col, cx).unwrap_or_default()),
            )
    }

    fn cell_label(&self, row: usize, col: usize, cx: &App) -> Option<SharedString> {
        let state = self.models.read(cx);
        let index = *state.browser.display_indices.get(row)?;
        let entry = &state.browser.files[index];
        let metadata = state.browser.file_info.get(&entry.name);
        Some(
            match col {
                0 => entry.name.clone(),
                1 => entry_kind(entry, state.strings().folder_kind),
                2 if !entry.is_dir => metadata
                    .map(|(size, _)| format_size(*size))
                    .unwrap_or_default(),
                3 => metadata
                    .map(|(_, modified)| modified.clone())
                    .unwrap_or_default(),
                _ => String::new(),
            }
            .into(),
        )
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let state = self.models.read(cx);
        let s = state.strings();
        let message = if state.session.selected_bundle.is_none() {
            s.select_app.to_owned()
        } else {
            match &state.browser.file_load_state {
                FileLoadState::Error(error) => format!("{}{error}", s.error_prefix),
                FileLoadState::Loading => s.op_loading.to_owned(),
                _ if !state.browser.filter_text.is_empty() => s.no_match.to_owned(),
                _ => s.no_files.to_owned(),
            }
        };
        let models = self.models.clone();
        let focus = self.focus.clone();
        h_flex()
            .size_full()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(message)
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if window.has_active_dialog(cx)
                    || event.modifiers.control
                    || event.modifiers.shift
                    || !can_browse(models.read(cx))
                {
                    return;
                }
                focus.focus(window, cx);
                models.update(cx, |state, cx| {
                    if !can_browse(state) {
                        return;
                    }
                    state.browser.selected_files.clear();
                    state.browser.anchor_file = None;
                    state.browser.cursor_file = None;
                    if let Some(views) = &state.views {
                        App::notify(cx, views.browser);
                    }
                });
            })
    }
}

fn select_row(state: &mut Models, row: usize, ctrl: bool, shift: bool) {
    let b = &mut state.browser;
    let Some(&index) = b.display_indices.get(row) else {
        return;
    };
    let name = b.files[index].name.clone();
    b.cursor_file = Some(name.clone());
    Models::apply_selection(
        &mut b.selected_files,
        &mut b.anchor_file,
        (row, name, ctrl, shift),
        &b.files,
        &b.display_indices,
    );
}

pub(super) fn can_browse(model: &Models) -> bool {
    model.session.selected_bundle.is_some() && !model.has_current_op()
}

fn navigate(models: &Entity<Models>, op: impl FnOnce(&mut Models), cx: &mut App) {
    models.update(cx, |state, cx| {
        if can_browse(state) {
            op(state);
            state.rebuild_display();
            state.refresh_views(cx);
        }
    });
}

#[derive(PartialEq, Eq)]
pub(super) struct BrowserTarget {
    generation: u64,
    bundle_id: String,
    path: String,
}
impl BrowserTarget {
    fn get(state: &Models) -> Option<Self> {
        Some(Self {
            generation: state.session.generation,
            bundle_id: state.selected_bundle_id()?,
            path: state.browser.current_path.clone(),
        })
    }
}

fn choose_upload(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    let target = BrowserTarget::get(models.read(cx));
    let models = models.clone();
    let picker = rfd::AsyncFileDialog::new()
        .set_title(models.read(cx).strings().tip_upload)
        .set_parent(window);
    window
        .spawn(cx, async move |cx| {
            let files = picker.pick_files().await;
            if let Some(files) = files {
                let _ = cx.update(|window, cx| {
                    if !window.has_active_dialog(cx)
                        && target == BrowserTarget::get(models.read(cx))
                    {
                        submit_upload(
                            &models,
                            files
                                .into_iter()
                                .map(|file| file.path().to_path_buf())
                                .collect(),
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
}

fn paste(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    let target = BrowserTarget::get(models.read(cx));
    let files = cx
        .background_executor()
        .spawn(async { super::helpers::read_clipboard_files() });
    let models = models.clone();
    window
        .spawn(cx, async move |cx| {
            let files = files.await;
            let _ = cx.update(|window, cx| {
                if !window.has_active_dialog(cx) && target == BrowserTarget::get(models.read(cx)) {
                    submit_upload(&models, files, cx);
                }
            });
        })
        .detach();
}

fn submit_upload(models: &Entity<Models>, paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    models.update(cx, |state, cx| {
        if !can_browse(state) {
            return;
        }
        let Some(bundle_id) = state.selected_bundle_id() else {
            return;
        };
        state.clear_transfers_if_idle();
        let cancel = state.new_cancel_flag();
        if state
            .send_command(DeviceCommand::UploadFiles {
                bundle_id,
                current_path: state.browser.current_path.clone(),
                paths,
                cancel,
                concurrency: state.settings.concurrency,
            })
            .is_err()
        {
            state.transfer.transfer_cancel = None;
        }
        state.refresh_views(cx);
    });
}

fn export(models: &Entity<Models>, window: &mut Window, cx: &mut App) {
    let state = models.read(cx);
    if !can_browse(state) || state.browser.selected_files.is_empty() {
        return;
    }
    let target = BrowserTarget::get(state);
    let files = state.browser.selected_files.clone();
    let models = models.clone();
    let picker = rfd::AsyncFileDialog::new()
        .set_title(state.strings().tip_export)
        .set_parent(window);
    window
        .spawn(cx, async move |cx| {
            let Some(directory) = picker.pick_folder().await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                models.update(cx, |state, cx| {
                    if target != BrowserTarget::get(state)
                        || files != state.browser.selected_files
                        || !can_browse(state)
                    {
                        return;
                    }
                    if let Some(bundle) = state.selected_bundle_id() {
                        state.trigger_export(&bundle, directory.path().to_path_buf());
                        state.refresh_views(cx);
                    }
                });
            });
        })
        .detach();
}
