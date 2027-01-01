//! The files at the end of a recap, and the keyboard in them.

use std::rc::Rc;

use app_ui_kit::list_cursor::ListKey;
use gpui_kit::*;

use super::ConversationView;
use super::paging::MessageScroll;
use crate::views::recap_tab::{RecapFile, RecapFiles};
use crate::views::shared_tab::{
    KeyedRows, MessageItemAction, RowKeys, SharedCommand, SharedRun, download_label, file_rows,
};

impl ConversationView {
    fn recap_rows(&self, cx: &App) -> KeyedRows {
        file_rows(self.initial_shared_items(cx))
    }

    fn recap_row_keys(&mut self, rows: &KeyedRows, window: &Window, cx: &Context<Self>) -> RowKeys {
        let has_to_scroll = self.recap_cursor.follow_row(rows, window).is_some();
        let marks = self.recap_cursor.marks(rows, window);
        let view = cx.weak_entity();
        RowKeys {
            marks: match has_to_scroll {
                true => marks.reveal_in(self.recap_scroll()),
                false => marks,
            },
            go_to: Rc::new(move |row, cx| {
                view.update(cx, |this, _| this.recap_cursor.go_to(row)).ok();
            }),
            on_key: Rc::new(cx.listener(Self::on_recap_file_key)),
            page: self.focus_handle.clone(),
        }
    }

    /// Without files only a place for the keyboard is left, if it is there.
    pub(super) fn recap_files(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<RecapFiles> {
        let rows = self.recap_rows(cx);
        if rows.is_empty() && !self.recap_cursor.has_focus(window) {
            return None;
        }
        let keys = self.recap_row_keys(&rows, window, cx);
        let items = self.initial_shared_items(cx);
        let downloads = self.item_download_states(&self.app.read(cx).downloads);
        let files = rows.iter().map(|(key, place)| {
            let download = downloads.get(place.source).and_then(Option::as_ref);
            RecapFile {
                key: key.clone(),
                index: place.source,
                item: items[place.source].clone(),
                download: download_label(download),
            }
        });
        Some(RecapFiles {
            files: files.collect(),
            generation: self.initial_shared_generation(),
            can_add_tab: self.tabs_to_change(cx).is_some(),
            keys,
            run: self.recap_file_run(cx),
        })
    }

    /// The rows ask for a `MessageItem`, which only works in the "Shared" tab.
    fn recap_file_run(&self, cx: &Context<Self>) -> SharedRun {
        let view = cx.weak_entity();
        Rc::new(move |command, window, cx| {
            if let SharedCommand::MessageItem(index, generation, action) = command {
                let command = SharedCommand::RecapItem(index, generation, action);
                view.update(cx, |this, cx| this.run_shared(command, window, cx))
                    .ok();
            }
        })
    }

    /// Home and End go to the first and the last file. The page keys scroll the page.
    pub(super) fn move_recap_cursor(
        &mut self,
        scroll: MessageScroll,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let by = match scroll {
            MessageScroll::Top => isize::MIN,
            MessageScroll::Bottom => isize::MAX,
            MessageScroll::PageUp | MessageScroll::PageDown => return false,
        };
        let has_keys = self.shows_recap() && self.recap_cursor.has_focus(window);
        if has_keys {
            let rows = self.recap_rows(cx);
            self.recap_cursor.move_by(&rows, by);
            cx.notify();
        }
        has_keys
    }

    fn on_recap_file_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.recap_rows(cx);
        let Some(key) = self.recap_cursor.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Some((_, place)) = rows.iter().find(|(row, _)| *row == pressed)
        {
            let generation = self.initial_shared_generation();
            let open = MessageItemAction::Open;
            self.run_shared(
                SharedCommand::RecapItem(place.source, generation, open),
                window,
                cx,
            );
        }
    }
}
