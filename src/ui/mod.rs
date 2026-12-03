mod browser;
mod dialogs;
mod helpers;
mod models;
mod types;

pub(crate) use dialogs::bind_button_keys;

use crate::{
    settings::Settings,
    worker::{CommandRequest, DeviceMessage, WorkerEvent},
};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Selectable, Sizable, Size, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    progress::Progress,
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableElement,
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder, *};
use helpers::format_size;
use models::Models;
use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
};
use types::{DeviceStatus, TransferStatus};

pub struct IHaulRoot {
    device: Entity<DeviceBar>,
    sidebar: Entity<AppSidebar>,
    browser: Entity<browser::FileBrowser>,
    transfers: Entity<TransferPanel>,
    _bridge: WorkerBridge,
}

#[derive(Clone)]
struct ViewLinks {
    device: EntityId,
    sidebar: EntityId,
    browser: EntityId,
    transfers: EntityId,
    models: EntityId,
}

impl ViewLinks {
    fn actions(&self, cx: &mut App) {
        cx.notify(self.sidebar);
        cx.notify(self.browser);
        cx.notify(self.transfers);
        cx.notify(self.models);
    }
}

struct WorkerBridge {
    _task: Task<()>,
}

impl IHaulRoot {
    pub fn new(
        settings: Settings,
        commands: mpsc::Sender<CommandRequest>,
        mut events: tokio::sync::mpsc::UnboundedReceiver<WorkerEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (settings_errors, mut errors) = tokio::sync::mpsc::unbounded_channel();
        let models = cx.new(|_| Models::new(commands, settings, settings_errors));
        let settings_model = models.downgrade();
        cx.spawn(async move |_, cx| {
            while let Some(error) = errors.recv().await {
                log::error!("{error}");
                if settings_model
                    .update(cx, |state, cx| state.set_status(error, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let device = cx.new(|_| DeviceBar {
            models: models.clone(),
        });
        let sidebar = cx.new(|_| AppSidebar {
            models: models.clone(),
            scroll: ScrollHandle::new(),
            icons: HashMap::new(),
        });
        let browser = cx.new(|cx| browser::FileBrowser::new(models.clone(), window, cx));
        let transfers = cx.new(|_| TransferPanel {
            models: models.clone(),
        });
        let links = ViewLinks {
            device: device.entity_id(),
            sidebar: sidebar.entity_id(),
            browser: browser.entity_id(),
            transfers: transfers.entity_id(),
            models: models.entity_id(),
        };
        models.update(cx, |state, _| state.views = Some(links.clone()));
        let saved = models.clone();
        window.on_window_should_close(cx, move |window, cx| {
            let bounds = window.window_bounds().get_bounds();
            let result = saved.update(cx, |state, _| {
                state.cancel_operations();
                state.settings.window_x = Some(bounds.origin.x.into());
                state.settings.window_y = Some(bounds.origin.y.into());
                state.settings.window_w = Some(bounds.size.width.into());
                state.settings.window_h = Some(bounds.size.height.into());
                state.settings.save_on_close()
            });
            if let Err(error) = result {
                log::error!("{error}");
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("iHaul")
                    .set_description(error)
                    .show();
            }
            true
        });

        let event_sidebar = sidebar.clone();
        let _bridge = WorkerBridge {
            _task: cx.spawn(async move |_, cx| {
                while let Some(event) = events.recv().await {
                    cx.update(|cx| {
                        let state = models.read(cx);
                        if !state.accepts_event(&event) {
                            return;
                        }
                        let was_busy = state.has_current_op();
                        let target = match &event.message {
                            DeviceMessage::ScanResult(_)
                            | DeviceMessage::DeviceDisconnected { .. } => links.sidebar,
                            DeviceMessage::StorageChanged { .. } => links.device,
                            DeviceMessage::FileListLoading | DeviceMessage::FileList(_) => {
                                links.browser
                            }
                            DeviceMessage::SyncProgress { .. }
                            | DeviceMessage::SyncFolders(_)
                            | DeviceMessage::SyncComparison(_)
                            | DeviceMessage::SyncFinished(_) => links.models,
                            _ => links.transfers,
                        };
                        let transfer_boundary = matches!(
                            &event.message,
                            DeviceMessage::UploadQueued { .. }
                                | DeviceMessage::DownloadQueued { .. }
                                | DeviceMessage::UploadDone { .. }
                                | DeviceMessage::DownloadDone { .. }
                                | DeviceMessage::UploadFailed { .. }
                                | DeviceMessage::DownloadFailed { .. }
                        );
                        models.update(cx, |state, cx| state.apply_message(event, cx));
                        if transfer_boundary {
                            cx.notify(links.browser);
                        }
                        let operation_changed = was_busy != models.read(cx).has_current_op();
                        if target == links.sidebar {
                            cx.notify(links.device);
                            event_sidebar.update(cx, |sidebar, cx| {
                                sidebar.reload_icons(cx);
                                cx.notify();
                            });
                            links.actions(cx);
                        } else if operation_changed {
                            links.actions(cx);
                        } else {
                            cx.notify(target);
                        }
                    });
                }
            }),
        };
        Self {
            device,
            sidebar,
            browser,
            transfers,
            _bridge,
        }
    }
}

impl Render for IHaulRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let browser = self.browser.clone();
        let pane_style = StyleRefinement {
            size: SizeRefinement {
                width: Some(relative(1.).into()),
                height: Some(relative(1.).into()),
            },
            ..Default::default()
        };
        v_flex()
            .size_full()
            .on_key_down(move |event, window, cx| {
                browser.update(cx, |browser, cx| browser.key(event, window, cx));
            })
            .bg(cx.theme().background)
            .child(self.device.clone())
            .child(
                div().flex_1().min_h_0().overflow_hidden().child(
                    h_resizable("main-panes")
                        .child(
                            resizable_panel()
                                .size(px(230.0))
                                .size_range(px(150.0)..px(500.0))
                                .child(self.sidebar.clone().cached(pane_style.clone())),
                        )
                        .child(resizable_panel().child(self.browser.clone().cached(pane_style))),
                ),
            )
            .child(self.transfers.clone())
    }
}

struct DeviceBar {
    models: Entity<Models>,
}
impl Render for DeviceBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.models.read(cx);
        let s = model.strings();
        let mut row = h_flex()
            .w_full()
            .gap_3()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().border);
        let info = match &model.session.device_status {
            DeviceStatus::Connected {
                device_name,
                model_name,
                storage_used,
                storage_total,
                ..
            } => {
                let name = if model_name.is_empty() {
                    device_name.clone()
                } else {
                    format!("{model_name} ({device_name})")
                };
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .text_color(cx.theme().success)
                            .child(IconName::CircleCheck),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                    .when_some(
                        storage_used
                            .zip(*storage_total)
                            .filter(|(_, total)| *total > 0),
                        |info, (used, total)| {
                            info.child(div().text_color(cx.theme().muted_foreground).child(
                                format!(
                                    "{} {} / {} {} ({}%) / {} {}",
                                    s.storage_free,
                                    format_size(total.saturating_sub(used)),
                                    s.storage_used,
                                    format_size(used),
                                    used.saturating_mul(100) / total,
                                    s.storage_total,
                                    format_size(total)
                                ),
                            ))
                        },
                    )
            }
            DeviceStatus::Error(error) => h_flex()
                .text_color(cx.theme().danger)
                .child(format!("{}{error}", s.error_prefix)),
            DeviceStatus::Unknown | DeviceStatus::Disconnected => h_flex()
                .gap_2()
                .child(gpui_kit::component::spinner::Spinner::new())
                .child(s.waiting),
        };
        row = row.child(
            info.flex_1()
                .min_w_0()
                .when_some(model.transfer.status_msg.as_ref(), |info, (message, _)| {
                    info.child(div().text_sm().child(message.clone()))
                }),
        );
        let models = self.models.clone();
        row.child(
            Button::new("settings-menu")
                .large()
                .icon(IconName::Settings)
                .tooltip(s.tip_settings)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let settings = models.clone();
                    let about = models.clone();
                    menu.item(PopupMenuItem::new(s.settings_title).on_click(
                        move |_, window, cx| dialogs::open_settings(&settings, window, cx),
                    ))
                    .item(
                        PopupMenuItem::new(s.about_title)
                            .on_click(move |_, window, cx| dialogs::open_about(&about, window, cx)),
                    )
                }),
        )
    }
}

struct AppSidebar {
    models: Entity<Models>,
    scroll: ScrollHandle,
    icons: HashMap<String, Arc<Image>>,
}

#[derive(Clone)]
struct FavoriteDrag(String);
struct FavoritePreview(String);
impl Render for FavoritePreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_2()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .child(self.0.clone())
    }
}

impl AppSidebar {
    fn reload_icons(&mut self, cx: &App) {
        self.icons = self
            .models
            .read(cx)
            .session
            .apps
            .iter()
            .filter_map(|app| {
                let png = app.icon_png.as_ref()?;
                Some((
                    app.bundle_id.clone(),
                    Arc::new(Image::from_bytes(ImageFormat::Png, png.clone())),
                ))
            })
            .collect();
    }
}

impl Render for AppSidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.models.read(cx);
        let s = model.strings();
        if model.session.apps.is_empty() {
            let hint = match model.session.device_status {
                DeviceStatus::Connected { .. } => s.no_apps,
                DeviceStatus::Error(_) => s.connect_failed,
                _ => s.waiting,
            };
            return div()
                .size_full()
                .p_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(hint)
                .into_any_element();
        }
        let udid = model.connected_udid();
        let favorites = udid
            .as_ref()
            .and_then(|udid| model.settings.favorites_by_device.get(udid));
        let mut list = v_flex()
            .id("apps")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_2()
            .gap_1();
        let busy = model.has_current_op();
        for (heading, favorite_section) in
            [(s.sidebar_favorites, true), (s.sidebar_all_apps, false)]
        {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(heading),
            );
            let ordered: Vec<_> = if favorite_section {
                favorites
                    .into_iter()
                    .flatten()
                    .filter_map(|id| model.session.apps.iter().find(|app| app.bundle_id == *id))
                    .collect()
            } else {
                model
                    .session
                    .apps
                    .iter()
                    .filter(|app| !favorites.is_some_and(|items| items.contains(&app.bundle_id)))
                    .collect()
            };
            for app in ordered {
                let id = app.bundle_id.clone();
                let label = app.display_name.clone();
                let is_favorite = favorites.is_some_and(|fav| fav.contains(&id));
                let selected = model.session.selected_bundle.as_ref() == Some(&id);
                let model_handle = self.models.clone();
                let click_id = id.clone();
                let context_id = id.clone();
                let context_model = self.models.clone();
                let button = Button::new("select-app")
                    .w_full()
                    .with_size(Size::Medium)
                    .ghost()
                    .selected(selected)
                    .when(selected, |button| {
                        button
                            .border_l_2()
                            .border_color(cx.theme().tokens.list_active_border)
                    })
                    .disabled(busy)
                    .child(
                        h_flex()
                            .gap_2()
                            .w_full()
                            .min_w_0()
                            .child(
                                div().size(px(24.0)).flex_shrink_0().children(
                                    self.icons
                                        .get(&id)
                                        .cloned()
                                        .map(|icon| img(icon).size_full()),
                                ),
                            )
                            .child(div().truncate().child(label.clone())),
                    )
                    .on_click(move |_, window, cx| {
                        if window.has_active_dialog(cx) {
                            return;
                        }
                        model_handle.update(cx, |state, cx| {
                            if state.has_current_op() {
                                return;
                            }
                            state.select_app(click_id.clone());
                            state.refresh_views(cx);
                        });
                    });
                let mut row = div()
                    .id(SharedString::from(format!("{favorite_section}-{id}")))
                    .child(button);
                if favorite_section && !busy {
                    let drop_model = self.models.clone();
                    row = row
                        .on_drag(FavoriteDrag(id.clone()), move |_, _, _, cx| {
                            cx.new(|_| FavoritePreview(label.clone()))
                        })
                        .on_drop(move |source: &FavoriteDrag, window, cx| {
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            drop_model
                                .update(cx, |state, cx| state.move_favorite(&source.0, &id, cx))
                        });
                }
                list = list.child(row.context_menu(move |menu, _, _| {
                    let id = context_id.clone();
                    let model = context_model.clone();
                    menu.item(
                        PopupMenuItem::new(if is_favorite {
                            s.ctx_remove_favorite
                        } else {
                            s.ctx_add_favorite
                        })
                        .on_click(move |_, window, cx| {
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            model.update(cx, |state, cx| state.toggle_favorite(&id, cx))
                        }),
                    )
                }));
            }
        }
        list.vertical_scrollbar(&self.scroll).into_any_element()
    }
}

struct TransferPanel {
    models: Entity<Models>,
}
impl Render for TransferPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.models.read(cx);
        let s = state.strings();
        let mut row = h_flex().w_full().gap_2().p_2().min_h(px(34.0));
        if !state.transfer.transfers.is_empty() {
            let count = state.transfer.transfers.len();
            let transfers = &state.transfer.transfers;
            let active = transfers
                .iter()
                .filter(|t| matches!(t.status, TransferStatus::Active))
                .count();
            let done = transfers
                .iter()
                .filter(|t| {
                    matches!(
                        t.status,
                        TransferStatus::Done
                            | TransferStatus::Cancelled
                            | TransferStatus::Failed(_)
                    )
                })
                .count();
            let failed = transfers
                .iter()
                .filter(|t| matches!(t.status, TransferStatus::Failed(_)))
                .count();
            let cancelled = transfers
                .iter()
                .any(|t| matches!(t.status, TransferStatus::Cancelled));
            let total: u64 = transfers.iter().map(|t| t.bytes_total).sum();
            let bytes: u64 = transfers.iter().map(|t| t.bytes_done).sum();
            let percent = if total == 0 {
                done as f32 / count as f32
            } else {
                bytes as f32 / total as f32
            } * 100.0;
            let speed = state
                .transfer
                .speed_checkpoints
                .front()
                .zip(state.transfer.speed_checkpoints.back())
                .map(|((from, first), (to, last))| {
                    last.saturating_sub(*first) as f64
                        / to.duration_since(*from).as_secs_f64().max(0.001)
                })
                .unwrap_or(0.0);
            if state.has_active_transfers() {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Progress::new("transfer-progress").value(percent)),
                );
                if active > 0 {
                    row = row.child(format!(
                        "{}{active}{} · {}{}",
                        s.xfer_active_pre,
                        s.xfer_active_suf,
                        format_size(speed as u64),
                        s.per_sec
                    ));
                    if speed > 0.0 {
                        row = row.child(s.format_remaining(
                            (total.saturating_sub(bytes) as f64 / speed).ceil() as u64,
                        ));
                    }
                }
                row = row.child(format!("{done}/{count}"));
            }
            if cancelled {
                row = row.child(s.sync_cancelled);
            }
            if let Some(last_error) = transfers.iter().rev().find_map(|item| match &item.status {
                TransferStatus::Failed(error) => Some(format!("{}: {error}", item.filename)),
                _ => None,
            }) {
                row = row.child(
                    div()
                        .id("transfer-error")
                        .text_color(cx.theme().danger)
                        .text_sm()
                        .tooltip(move |_, cx| {
                            cx.new(|_| {
                                gpui_kit::component::tooltip::Tooltip::new(last_error.clone())
                            })
                            .into()
                        })
                        .child(format!("{failed}{}", s.failed_suffix)),
                );
            }
        }
        row
    }
}
