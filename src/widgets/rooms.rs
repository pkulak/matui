use crate::matrix::Matrix;
use crate::matrix::roomcache::DecoratedRoom;
use matrix_sdk::room::Room;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::ListItem;
use std::cmp::Reverse;

use crate::app::App;
use crate::widgets::picker::{Entry, Picker};

/// The room switcher.
pub type Rooms = Picker<DecoratedRoom>;

impl Rooms {
    pub fn new(matrix: Matrix, current: Option<Room>) -> Self {
        let mut ret = Self::with_entries("Rooms", vec![]);
        ret.refresh(matrix, current);
        ret
    }

    // reload the rooms; otherwise the list is a snapshot from when it opened
    pub fn refresh(&mut self, matrix: Matrix, current: Option<Room>) {
        // the cursor stays on its room, unless it's at the top, where the
        // newest activity shows
        let selected = self
            .list_state
            .get()
            .selected()
            .filter(|&i| i > 0)
            .and_then(|i| self.filtered().get(i).map(|r| r.inner()));

        let mut rooms = matrix.fetch_rooms();
        sort_rooms(&mut rooms);

        // if the current room is at the top, put it at the bottom
        if let Some(current) = current
            && rooms.len() > 1
            && rooms.first().unwrap().inner.room_id() == current.room_id()
        {
            let first = rooms.remove(0);
            rooms.push(first);
        }

        self.entries = rooms;

        let at = selected.and_then(|room| {
            self.filtered()
                .iter()
                .position(|r| r.room_id() == room.room_id())
        });

        match at {
            Some(i) => self.list_state.get_mut().select(Some(i)),
            None => self.reset(),
        }
    }
}

impl Entry for DecoratedRoom {
    fn list_item(&self) -> ListItem<'_> {
        let name = self.name.to_string();
        let unread = self.unread_count();
        let highlights = self.highlight_count();

        let mut spans = vec![Span::from(name)];

        if unread > 0 {
            spans.push(Span::styled(
                format!(" ({})", unread),
                Style::default().fg(Color::DarkGray),
            ));
        }

        if highlights > 0 {
            spans.push(Span::styled(
                format!(" ({})", highlights),
                Style::default().fg(Color::Green),
            ));
        }

        let mut lines = Text::from(Line::from(spans));
        lines.extend(Text::from(preview_line(
            self.last_sender.as_deref(),
            self.last_message.as_deref(),
        )));

        ListItem::new(lines)
    }

    fn matches(&self, pattern: &str) -> bool {
        self.name.to_string().to_lowercase().contains(pattern)
    }

    fn pick(self) -> Box<dyn FnOnce(&mut App)> {
        let room = self.inner();

        Box::new(|app| {
            app.select_room(room);
            app.close_popup();
        })
    }
}

/// The gray `sender: message` line under an entry, blank without either.
pub fn preview_line(sender: Option<&str>, message: Option<&str>) -> Line<'static> {
    let text = match (sender, message) {
        (Some(sender), Some(message)) => format!("{}: {}", sender, message),
        _ => String::new(),
    };

    Line::from(Span::styled(text, Style::default().fg(Color::DarkGray)))
}

/// Unread rooms first, then the most recently active, with rooms that have no
/// recency stamp last.
pub fn sort_rooms(rooms: &mut [DecoratedRoom]) {
    rooms.sort_by_key(|r| Reverse((r.unread_count() > 0, r.recency_stamp.map(u64::from))));
}
