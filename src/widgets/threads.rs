use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::ListItem;

use crate::app::App;
use crate::matrix::threads::Thread;
use crate::widgets::picker::{Entry, Picker};
use crate::widgets::rooms::preview_line;

/// A room's threads, to open one.
pub type Threads = Picker<Thread>;

impl Threads {
    pub fn new(threads: Vec<Thread>) -> Self {
        Self::with_entries("Threads", threads)
    }
}

impl Entry for Thread {
    fn list_item(&self) -> ListItem<'_> {
        let title = match &self.title {
            Some(title) => Span::from(title.as_str()),
            None => Span::styled(
                "(message unavailable)",
                Style::default().fg(Color::DarkGray),
            ),
        };

        let mut lines = Text::from(Line::from(title));
        lines.extend(Text::from(preview_line(
            self.last_sender.as_deref(),
            self.last_message.as_deref(),
        )));

        ListItem::new(lines)
    }

    fn matches(&self, pattern: &str) -> bool {
        let title = self.title.as_deref().unwrap_or_default();
        title.to_lowercase().contains(pattern)
    }

    fn pick(self) -> Box<dyn FnOnce(&mut App)> {
        Box::new(|app| {
            app.close_popup();
            app.select_thread(self.room, self.root);
        })
    }
}
