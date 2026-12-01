use crate::app::App;
use crate::{close, consumed};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{
    Block, BorderType, Borders, List, ListItem, ListState, StatefulWidget, Widget,
};
use std::cell::Cell;

use crate::widgets::EventResult::Consumed;
use crate::widgets::get_margin;
use crate::widgets::textinput::TextInput;

use super::EventResult;

/// Something to pick from a searchable list, such as a room.
pub trait Entry: Clone {
    fn list_item(&self) -> ListItem<'_>;

    /// Whether the search matches, given in lowercase.
    fn matches(&self, pattern: &str) -> bool;

    /// What picking it does.
    fn pick(self) -> Box<dyn FnOnce(&mut App)>;
}

/// A searchable list to pick an entry from, such as the room switcher.
pub struct Picker<T> {
    pub textinput: TextInput,
    pub entries: Vec<T>,
    pub list_state: Cell<ListState>,
    title: &'static str,
}

impl<T: Entry> Picker<T> {
    pub fn with_entries(title: &'static str, entries: Vec<T>) -> Self {
        let mut ret = Self {
            textinput: TextInput::new("Search".to_string(), true, false),
            entries,
            list_state: Cell::new(ListState::default()),
            title,
        };

        ret.reset();
        ret
    }

    pub fn widget(&self) -> PickerWidget<'_, T> {
        PickerWidget { picker: self }
    }

    pub fn mouse_event(&mut self, event: &MouseEvent) {
        self.textinput.mouse_event(event);
    }

    pub fn paste_event(&mut self, value: &str) -> EventResult {
        if let Consumed(_) = self.textinput.paste_event(value) {
            self.reset();
            consumed!()
        } else {
            EventResult::Ignored
        }
    }

    pub fn key_event(&mut self, input: &KeyEvent) -> EventResult {
        match input.code {
            KeyCode::Esc => close!(),
            KeyCode::Down => {
                self.next();
                consumed!()
            }
            KeyCode::Up => {
                self.previous();
                consumed!()
            }
            KeyCode::Enter => match self.selected() {
                Some(entry) => Consumed(entry.pick()),
                None => EventResult::Ignored,
            },
            _ => {
                if let Consumed(_) = self.textinput.key_event(input) {
                    self.reset();
                    consumed!()
                } else {
                    EventResult::Ignored
                }
            }
        }
    }

    fn next(&mut self) {
        let len = self.filtered().len();

        if len == 0 {
            return;
        }

        let mut state = self.list_state.take();

        let i = match state.selected() {
            Some(i) => {
                if i >= len - 1 {
                    0
                } else {
                    i + 1
                }
            }
            None => 0,
        };

        state.select(Some(i));
        self.list_state.set(state);
    }

    fn previous(&mut self) {
        let len = self.filtered().len();

        if len == 0 {
            return;
        }

        let mut state = self.list_state.take();

        let i = match state.selected() {
            Some(i) => {
                if i == 0 {
                    len - 1
                } else {
                    i - 1
                }
            }
            None => 0,
        };

        state.select(Some(i));
        self.list_state.set(state);
    }

    pub(super) fn reset(&mut self) {
        let mut state = self.list_state.take();
        state.select(Some(0));
        self.list_state.set(state);
    }

    pub(super) fn filtered(&self) -> Vec<&T> {
        let pattern = self.textinput.value.to_lowercase();

        self.entries
            .iter()
            .filter(|e| e.matches(&pattern))
            .collect()
    }

    /// The entries the search matches, as shown.
    #[cfg(test)]
    pub fn shown(&self) -> Vec<&T> {
        self.filtered()
    }

    pub(super) fn selected(&self) -> Option<T> {
        let filtered = self.filtered();

        if filtered.is_empty() {
            return None;
        }

        match self.list_state.get().selected() {
            Some(i) => filtered.get(i).map(|&e| e.clone()),
            None => Some(filtered[0].clone()),
        }
    }
}

pub struct PickerWidget<'a, T> {
    picker: &'a Picker<T>,
}

impl<T: Entry> Widget for PickerWidget<'_, T> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = Layout::default()
            .direction(Direction::Horizontal)
            .vertical_margin(2)
            .horizontal_margin(get_margin(area.width, 60))
            .constraints([Constraint::Percentage(100)])
            .split(area)[0];

        buf.merge(&Buffer::empty(area));

        // Render the main block
        let block = Block::default()
            .title(self.picker.title)
            .title_alignment(Alignment::Center)
            .style(Style::default().bg(Color::Reset))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded);

        block.render(area, buf);

        let splits = Layout::default()
            .direction(Direction::Vertical)
            .vertical_margin(2)
            .horizontal_margin(2)
            .constraints([Constraint::Length(3), Constraint::Percentage(100)])
            .split(area);

        self.picker.textinput.widget().render(splits[0], buf);

        let items: Vec<ListItem> = self
            .picker
            .filtered()
            .into_iter()
            .map(Entry::list_item)
            .collect();

        let area = Layout::default()
            .horizontal_margin(1)
            .constraints([Constraint::Percentage(100)])
            .split(splits[1])[0];

        let mut list_state = self.picker.list_state.take();
        let list = List::new(items).highlight_symbol("> ");
        StatefulWidget::render(list, area, buf, &mut list_state);
        self.picker.list_state.set(list_state)
    }
}
