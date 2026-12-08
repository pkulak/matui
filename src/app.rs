use crossterm::event::{KeyEvent, MouseEvent};
use log::warn;
use matrix_sdk::room::Room;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use tokio::runtime::Handle;

use crate::event::{Event, EventHandler};
use crate::matrix::Matrix;
use crate::widgets::EventResult;
use crate::widgets::chat::Chat;
use crate::widgets::command::Command;
use crate::widgets::compose::Compose;
use crate::widgets::confirm::Confirm;
use crate::widgets::create::Create;
use crate::widgets::error::Error;
use crate::widgets::help::Help;
use crate::widgets::progress::Progress;
use crate::widgets::qr::Qr;
use crate::widgets::recover::Recover;
use crate::widgets::rooms::Rooms;
use crate::widgets::search::Search;
use crate::widgets::signin::Signin;
use crate::widgets::threads::Threads;
use crate::widgets::upload::Upload;
use ratatui::Frame;

/// Which notices a withdrawal closes: a progress popup, or the popups of
/// one verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeId(u64);

impl NoticeId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NoticeId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// What's underneath the popups.
#[allow(clippy::large_enum_variant)]
pub enum Session {
    /// Signed in, or restoring a saved session: the chat.
    SignedIn,
    /// Signing in, at the step the screen shows.
    SignedOut(Signin),
}

/// Application.
pub struct App {
    /// Is the application running?
    pub running: bool,
    pub exit_notice: Option<&'static str>,

    /// How many ticks have passed?
    pub timestamp: usize,

    pub session: Session,

    /// Hold on to all our widgets.
    pub popup: Option<Popup>,
    /// Popups waiting for the slot: those covered by a popup opened over
    /// them, most recent first, then notices in arrival order. Something is
    /// always showing while any wait.
    pub waiting: VecDeque<Popup>,
    pub view: Option<View>,

    /// And our Matrix client
    pub matrix: Matrix,

    /// Every room we've already asked about joining
    pub invites_seen: HashSet<OwnedRoomId>,
}

impl App {
    pub fn new(send: Sender<Event>, handle: Handle) -> Self {
        Self {
            running: true,
            exit_notice: None,
            timestamp: 0,
            session: Session::SignedIn,
            popup: None,
            waiting: VecDeque::new(),
            view: None,
            matrix: Matrix::new(send, handle),
            invites_seen: HashSet::new(),
        }
    }

    pub fn select_room(&mut self, room: Room) {
        // don't re-select the same room
        if self
            .current_room()
            .is_some_and(|r| r.room_id() == room.room_id())
        {
            return;
        }

        let Some(chat) = Chat::try_new(self.matrix.clone(), room.clone()) else {
            warn!("could not switch to room");
            return;
        };

        self.view = Some(View {
            room: chat,
            thread: None,
        });
        self.matrix.subscribe_to_room(&room);
        self.matrix.room_opened_event(&room);
    }

    /// Open a thread over its room, such as from a notification, however
    /// long ago it started.
    pub fn select_thread(&mut self, room: Room, root: OwnedEventId) {
        let room_id = room.room_id().to_owned();
        self.select_room(room);

        let Some(view) = &self.view else {
            return;
        };

        // the room didn't open, or the thread already is
        if view.room.room().room_id() != room_id
            || view.thread.as_ref().and_then(Chat::thread_root) == Some(&*root)
        {
            return;
        }

        match view.room.thread(root) {
            Ok(thread) => self.open_thread(thread),
            Err(e) => self.show_notice(Popup::Error(Error::new(e.to_string()))),
        }
    }

    /// The open room, if any.
    pub fn current_room(&self) -> Option<Room> {
        self.view.as_ref().map(|v| v.room.room())
    }

    /// Show the latest rooms in the room switcher, if it's open.
    pub fn refresh_rooms(&mut self) {
        let current = self.current_room();

        if let Some(Popup::Rooms(rooms)) = &mut self.popup {
            rooms.refresh(self.matrix.clone(), current);
        }
    }

    /// The chat being looked at: the thread if one is open, or the room.
    pub fn focused(&self) -> Option<&Chat> {
        self.view
            .as_ref()
            .map(|v| v.thread.as_ref().unwrap_or(&v.room))
    }

    pub fn focused_mut(&mut self) -> Option<&mut Chat> {
        self.view
            .as_mut()
            .map(|v| v.thread.as_mut().unwrap_or(&mut v.room))
    }

    /// Every open chat: the room's, then the thread's.
    pub fn chats_mut(&mut self) -> impl Iterator<Item = &mut Chat> {
        self.view
            .iter_mut()
            .flat_map(|v| std::iter::once(&mut v.room).chain(v.thread.as_mut()))
    }

    /// Show a thread of the open room.
    pub fn open_thread(&mut self, thread: Chat) {
        if let Some(view) = &mut self.view
            && let Some(root) = thread.thread_root()
        {
            self.matrix.thread_opened_event(root);
            view.thread = Some(thread);
        }
    }

    /// Go back from a thread to its room.
    pub fn close_thread(&mut self) {
        if let Some(view) = &mut self.view {
            self.matrix.thread_closed_event();
            view.thread = None;
        }
    }

    /// Close the open room and go back to the room switcher, as at startup.
    pub fn close_room(&mut self) {
        self.view = None;
        self.matrix.room_closed_event();
        self.open_popup(Popup::Rooms(Rooms::new(self.matrix.clone(), None)));
    }

    /// Show a popup over whatever is showing, which comes back when it
    /// closes.
    pub fn open_popup(&mut self, popup: Popup) {
        if let Some(covered) = self.popup.replace(popup) {
            self.waiting.push_front(covered);
        }
    }

    /// Show a popup in place of whatever is showing, such as a popup's next
    /// step.
    pub fn replace_popup(&mut self, popup: Popup) {
        self.popup = Some(popup);
    }

    /// Show a popup matui raised. It replaces the room switcher or a
    /// progress popup, and otherwise waits its turn.
    pub fn show_notice(&mut self, popup: Popup) {
        match &self.popup {
            None | Some(Popup::Rooms(_) | Popup::Progress(_)) => self.popup = Some(popup),
            Some(_) => self.waiting.push_back(popup),
        }
    }

    /// Close the popup showing, and show the next notice waiting. A progress
    /// popup gives way to anything behind it, since its work sends any error
    /// before its completion. With nothing waiting and no room open, there's
    /// nothing behind the popups, so go back to the room switcher.
    pub fn close_popup(&mut self) {
        self.popup = self.waiting.pop_front();

        while matches!(self.popup, Some(Popup::Progress(_))) && !self.waiting.is_empty() {
            self.popup = self.waiting.pop_front();
        }

        if self.popup.is_none() && self.view.is_none() {
            let rooms = Rooms::new(self.matrix.clone(), None);

            if !rooms.entries.is_empty() {
                self.popup = Some(Popup::Rooms(rooms));
            }
        }
    }

    /// Close every popup with this ID, whether it's showing or waiting.
    pub fn withdraw(&mut self, id: NoticeId) {
        let is_it = |p: &Popup| p.id() == Some(id);

        self.waiting.retain(|p| !is_it(p));

        if self.popup.as_ref().is_some_and(is_it) {
            self.close_popup();
        }
    }

    /// Change the text of this progress popup, showing or waiting.
    pub fn update_progress(&mut self, id: NoticeId, text: &str) {
        let popups = self.popup.iter_mut().chain(self.waiting.iter_mut());

        for popup in popups {
            if let Popup::Progress(progress) = popup
                && progress.id == id
            {
                progress.set_text(text);
            }
        }
    }

    /// Handles the tick event of the terminal. Returns true if this tick
    /// should trigger a render.
    pub fn tick(&mut self) -> bool {
        // if this is the very first tick, initialize and move on
        if self.timestamp == 0 {
            self.timestamp += 1;
            self.matrix.init();
            return true;
        }

        let mut render = false;

        // send out the ticks
        if let Session::SignedOut(signin) = &mut self.session {
            signin.tick_event(self.timestamp);
            render = true;
        }

        if let Some(w) = self.popup.as_mut() {
            w.tick_event(self.timestamp);
            render = true;
        }

        for chat in self.chats_mut() {
            render |= chat.tick_event();
        }

        if self.timestamp.is_multiple_of(240) {
            render = true;
        }

        self.timestamp += 1;
        render
    }

    /// Renders the user interface widgets.
    pub fn render(&mut self, frame: &mut Frame) {
        if let Session::SignedOut(signin) = &self.session {
            frame.render_widget(signin.widget(), frame.area());
        } else if let Some(chat) = self.focused() {
            frame.render_widget(chat.widget(), frame.area());
        }

        if let Some(w) = &self.popup {
            w.render(frame);
        }
    }
}

/// The open room, and a thread of it shown on top. Both keep receiving
/// events.
pub struct View {
    pub room: Chat,
    pub thread: Option<Chat>,
}

// As far as I can tell, there's no way to use dynamic dispatch here, so
// instead we'll use a giant enum. I tried for way too long and just have
// to give up before I lose it. PRs welcome if there's a better way!
#[allow(clippy::large_enum_variant)]
pub enum Popup {
    Command(Command),
    Confirm(Confirm),
    Compose(Compose),
    Create(Create),
    Error(Error),
    Progress(Progress),
    Qr(Qr),
    Recover(Recover),
    Rooms(Rooms),
    Search(Search),
    Threads(Threads),
    Upload(Upload),
    Help(Help),
}

impl Popup {
    /// The ID that withdraws this popup, if anything can.
    fn id(&self) -> Option<NoticeId> {
        match self {
            Popup::Progress(w) => Some(w.id),
            Popup::Confirm(w) => w.id(),
            _ => None,
        }
    }

    pub fn key_event(&mut self, event: &KeyEvent, handler: &EventHandler) -> EventResult {
        match self {
            Popup::Command(w) => w.key_event(event),
            Popup::Confirm(w) => w.key_event(event),
            Popup::Compose(w) => w.key_event(event, handler),
            Popup::Create(w) => w.key_event(event),
            Popup::Error(w) => w.key_event(event),
            Popup::Progress(_) => EventResult::Ignored,
            Popup::Qr(w) => w.key_event(event, handler),
            Popup::Recover(w) => w.key_event(event),
            Popup::Rooms(w) => w.key_event(event),
            Popup::Search(w) => w.key_event(event),
            Popup::Threads(w) => w.key_event(event),
            Popup::Help(w) => w.key_event(event),
            Popup::Upload(w) => w.key_event(event),
        }
    }

    pub fn mouse_event(&mut self, event: &MouseEvent) {
        match self {
            Popup::Command(w) => w.mouse_event(event),
            Popup::Compose(w) => w.mouse_event(event),
            Popup::Create(w) => w.mouse_event(event),
            Popup::Qr(w) => w.mouse_event(event),
            Popup::Recover(w) => w.mouse_event(event),
            Popup::Rooms(w) => w.mouse_event(event),
            Popup::Search(w) => w.mouse_event(event),
            Popup::Threads(w) => w.mouse_event(event),
            Popup::Upload(w) => w.mouse_event(event),
            Popup::Confirm(_) | Popup::Error(_) | Popup::Progress(_) | Popup::Help(_) => {}
        }
    }

    pub fn paste_event(&mut self, value: &str) -> EventResult {
        match self {
            Popup::Command(w) => w.paste_event(value),
            Popup::Compose(w) => w.paste_event(value),
            Popup::Create(w) => w.paste_event(value),
            Popup::Qr(w) => w.paste_event(value),
            Popup::Recover(w) => w.paste_event(value),
            Popup::Rooms(w) => w.paste_event(value),
            Popup::Search(w) => w.paste_event(value),
            Popup::Threads(w) => w.paste_event(value),
            Popup::Upload(w) => w.paste_event(value),
            Popup::Confirm(_) | Popup::Error(_) | Popup::Progress(_) | Popup::Help(_) => {
                EventResult::Ignored
            }
        }
    }

    pub fn tick_event(&mut self, timestamp: usize) -> bool {
        if let Popup::Progress(w) = self {
            w.tick_event(timestamp);
            return true;
        };

        false
    }

    pub fn render(&self, frame: &mut Frame) {
        match self {
            Popup::Command(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Confirm(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Compose(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Create(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Error(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Progress(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Qr(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Recover(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Rooms(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Search(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Threads(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Help(w) => frame.render_widget(w.widget(), frame.area()),
            Popup::Upload(w) => frame.render_widget(w.widget(), frame.area()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use crossterm::event::{KeyCode, KeyModifiers};
    use matrix_sdk::Client;
    use matrix_sdk::ruma::exports::serde_json::json;
    use matrix_sdk::ruma::{EventId, RoomId, event_id, room_id, user_id};
    use matrix_sdk::test_utils::mocks::MatrixMockServer;
    use matrix_sdk_test::event_factory::EventFactory;
    use matrix_sdk_test::{InvitedRoomBuilder, JoinedRoomBuilder};

    use super::*;
    use crate::handler::{
        MatuiEvent, handle_app_event, handle_blur_event, handle_focus_event, handle_key_event,
        handle_mouse_event,
    };
    use crate::selection::tests::{at, drag_to, end, highlighted, press as mouse_press};
    use crate::widgets::chat::tests::{joined, sync};
    use crate::widgets::message::tests::text_event;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Duration;

    /// An app with nothing showing and no client, sending to the returned
    /// receiver.
    pub(crate) fn test_app() -> (App, Receiver<Event>) {
        let (sender, receiver) = channel();
        (App::new(sender, Handle::current()), receiver)
    }

    /// An app signed in to a mock server, with one joined room in its room
    /// list.
    async fn app_with_room() -> (MatrixMockServer, Client, App, Room, Receiver<Event>) {
        let (app, events) = test_app();
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let room = server
            .sync_joined_room(&client, room_id!("!room:localhost"))
            .await;

        app.matrix.set_client(client.clone());
        app.matrix.add_room(room.clone()).await;

        (server, client, app, room, events)
    }

    #[tokio::test]
    async fn the_switcher_gives_way_to_a_notice_and_comes_back() {
        let (_server, _client, mut app, _room, _events) = app_with_room().await;
        handle_app_event(MatuiEvent::SyncComplete, &mut app);
        assert!(matches!(app.popup, Some(Popup::Rooms(_))));

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);
        offer_verification(&mut app);
        assert!(matches!(app.popup, Some(Popup::Error(_))));

        // not while anything is queued
        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Rooms(_))));
    }

    /// The room under the room switcher's cursor.
    fn selected(app: &App) -> &str {
        let Some(Popup::Rooms(rooms)) = &app.popup else {
            panic!("the room switcher isn't open");
        };

        rooms.entries[rooms.list_state.get().selected().unwrap()]
            .room_id()
            .as_str()
    }

    #[tokio::test]
    async fn the_switcher_updates_and_keeps_the_cursor_on_its_room() {
        let (server, client, mut app, _room, _events) = app_with_room().await;
        let matrix = app.matrix.clone();

        let join = async |id: &str| {
            let room = server
                .sync_joined_room(&client, &RoomId::parse(id).unwrap())
                .await;
            matrix.add_room(room).await;
        };

        join("!other:localhost").await;
        handle_app_event(MatuiEvent::SyncComplete, &mut app);

        // the newest rooms come first
        press(&mut app, &[KeyCode::Down]);
        assert_eq!(selected(&app), "!room:localhost");

        join("!new:localhost").await;
        handle_app_event(MatuiEvent::RoomsChanged, &mut app);
        assert_eq!(selected(&app), "!room:localhost");

        // but at the top, it stays at the top
        press(&mut app, &[KeyCode::Up, KeyCode::Up]);
        assert_eq!(selected(&app), "!new:localhost");

        join("!newer:localhost").await;
        handle_app_event(MatuiEvent::RoomsChanged, &mut app);
        assert_eq!(selected(&app), "!newer:localhost");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_being_looked_at_counts_as_read() {
        let (mut app, _events) = test_app();
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let room = server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id!("!room:localhost"))
                    .set_unread_notifications_count(json!({ "notification_count": 2 })),
            )
            .await;

        app.matrix.set_client(client.clone());
        app.matrix.add_room(room.clone()).await;

        // opened from a notification, out of focus
        handle_blur_event(&mut app);
        tokio::task::block_in_place(|| app.select_room(room));
        assert_eq!(app.matrix.fetch_rooms()[0].unread_count(), 2);

        handle_focus_event(&mut app);
        assert_eq!(app.matrix.fetch_rooms()[0].unread_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn selecting_a_thread_opens_it_over_its_room() {
        let (_server, _client, mut app, room, _events) = app_with_room().await;
        let root = event_id!("$root:localhost");

        tokio::task::block_in_place(|| app.select_thread(room.clone(), root.to_owned()));

        let view = app.view.as_ref().unwrap();
        assert_eq!(view.room.room().room_id(), room.room_id());
        assert_eq!(view.thread.as_ref().and_then(Chat::thread_root), Some(root));
        assert!(app.matrix.sees(room.room_id(), Some(root)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_every_popup_leaves_an_open_room_showing() {
        let (_server, _client, mut app, room, _events) = app_with_room().await;
        tokio::task::block_in_place(|| app.select_room(room));
        assert!(app.view.is_some());

        app.open_popup(Popup::Help(Help::default()));
        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);

        app.close_popup();
        app.close_popup();
        assert!(app.popup.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn esc_closes_the_room_and_shows_the_switcher() {
        let (_server, _client, mut app, room, _events) = app_with_room().await;
        tokio::task::block_in_place(|| app.select_room(room.clone()));

        let key = KeyEvent::from(KeyCode::Esc);
        handle_key_event(key, &mut app, &EventHandler::without_terminal()).unwrap();

        assert!(app.view.is_none());
        assert!(matches!(app.popup, Some(Popup::Rooms(_))));
        assert!(!app.matrix.sees(room.room_id(), None));
    }

    #[tokio::test]
    async fn each_invite_is_asked_about_once() {
        let (server, client, mut app, _room, _events) = app_with_room().await;
        let invited = server
            .sync_room(
                &client,
                InvitedRoomBuilder::new(room_id!("!invite:localhost")),
            )
            .await;
        app.open_popup(Popup::Help(Help::default()));

        for _ in 0..2 {
            handle_app_event(
                MatuiEvent::Invited(invited.clone(), "Join?".to_string()),
                &mut app,
            );
        }

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Rooms(_))));
    }

    #[tokio::test]
    async fn an_error_shows_its_popup() {
        let (mut app, _events) = test_app();

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);

        assert!(matches!(app.popup, Some(Popup::Error(_))));
    }

    fn offer_verification(app: &mut App) {
        handle_app_event(
            MatuiEvent::VerificationOffered {
                other_session: true,
            },
            app,
        );
    }

    #[tokio::test]
    async fn a_notice_waits_behind_an_input_popup() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Search(Search::default()));

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);
        assert!(matches!(app.popup, Some(Popup::Search(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Error(_))));
    }

    #[tokio::test]
    async fn a_qr_login_failure_replaces_the_popup_waiting_for_it() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Qr(Qr::code("code".to_string())));

        handle_app_event(MatuiEvent::QrLoginFailed("denied".to_string()), &mut app);

        assert!(matches!(app.popup, Some(Popup::Error(_))));
        assert!(app.waiting.is_empty());
    }

    #[tokio::test]
    async fn queued_notices_show_in_arrival_order() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Search(Search::default()));

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);
        offer_verification(&mut app);

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Error(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));

        app.close_popup();
        assert!(app.popup.is_none());
    }

    #[tokio::test]
    async fn a_popup_the_user_opens_covers_a_notice() {
        let (mut app, _events) = test_app();
        offer_verification(&mut app);

        app.open_popup(Popup::Help(Help::default()));
        assert!(matches!(app.popup, Some(Popup::Help(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));
    }

    /// Press these keys in the popup showing, as the user would.
    fn press(app: &mut App, keys: &[KeyCode]) {
        for &key in keys {
            let key = KeyEvent::from(key);

            let result = match app.popup.as_mut() {
                Some(Popup::Command(w)) => w.key_event(&key),
                Some(Popup::Confirm(w)) => w.key_event(&key),
                Some(Popup::Rooms(w)) => w.key_event(&key),
                Some(Popup::Threads(w)) => w.key_event(&key),
                _ => panic!("no popup to press keys in"),
            };

            if let EventResult::Consumed(f) = result {
                f(app);
            }
        }
    }

    #[tokio::test]
    async fn the_recovery_key_takes_the_offers_place() {
        let (mut app, _events) = test_app();
        offer_verification(&mut app);

        press(&mut app, &[KeyCode::Tab, KeyCode::Enter]);
        assert!(matches!(app.popup, Some(Popup::Recover(_))));

        app.close_popup();
        assert!(app.popup.is_none());
    }

    #[tokio::test]
    async fn closing_a_commands_error_goes_back_to_the_command() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Command(Command::default()));

        press(&mut app, &[KeyCode::Char('x'), KeyCode::Enter]);
        assert!(matches!(app.popup, Some(Popup::Error(_))));

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Command(_))));
    }

    #[tokio::test]
    async fn sending_a_message_leaves_the_prompt_behind_it_showing() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Search(Search::default()));
        offer_verification(&mut app);

        // the compose popup closes as it sends, then the send shows progress
        app.close_popup();
        let sending = start_progress(&mut app);
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));

        handle_app_event(MatuiEvent::Withdraw(sending), &mut app);
        assert!(matches!(app.popup, Some(Popup::Confirm(_))));

        app.close_popup();
        assert!(app.popup.is_none());
    }

    fn start_progress(app: &mut App) -> NoticeId {
        let id = NoticeId::next();
        handle_app_event(
            MatuiEvent::ProgressStarted(id, "Working.".to_string(), 0),
            app,
        );
        id
    }

    fn showing_progress(app: &App) -> Option<NoticeId> {
        match &app.popup {
            Some(Popup::Progress(p)) => Some(p.id),
            _ => None,
        }
    }

    #[tokio::test]
    async fn completing_progress_closes_only_its_own_popup() {
        let (mut app, _events) = test_app();

        // one progress popup waits behind another
        let recovering = start_progress(&mut app);
        let downloading = start_progress(&mut app);

        handle_app_event(MatuiEvent::Withdraw(recovering), &mut app);
        assert_eq!(showing_progress(&app), Some(downloading));

        handle_app_event(MatuiEvent::Withdraw(downloading), &mut app);
        assert!(app.popup.is_none());
    }

    #[tokio::test]
    async fn recovering_closes_the_key_popup_and_shows_progress() {
        let (_server, _client, mut app, _room, events) = app_with_room().await;
        app.open_popup(Popup::Recover(Recover::default()));

        let Some(Popup::Recover(recover)) = app.popup.as_mut() else {
            unreachable!()
        };
        let EventResult::Consumed(f) = recover.key_event(&KeyEvent::from(KeyCode::Enter)) else {
            panic!("recover ignored Enter");
        };
        f(&mut app);

        let next = async {
            loop {
                tokio::task::yield_now().await;

                if let Ok(Event::Matui(event)) = events.try_recv() {
                    return event;
                }
            }
        };
        let started = tokio::time::timeout(std::time::Duration::from_secs(5), next)
            .await
            .expect("an event");
        assert!(matches!(started, MatuiEvent::ProgressStarted(..)));

        handle_app_event(started, &mut app);
        assert!(showing_progress(&app).is_some());
    }

    #[tokio::test]
    async fn completing_queued_progress_unqueues_only_it() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Search(Search::default()));

        let first = start_progress(&mut app);
        let second = start_progress(&mut app);

        handle_app_event(MatuiEvent::Withdraw(first), &mut app);
        assert!(matches!(app.popup, Some(Popup::Search(_))));

        app.close_popup();
        assert_eq!(showing_progress(&app), Some(second));
    }

    #[tokio::test]
    async fn a_covered_qr_progress_popup_goes_when_the_flow_ends() {
        let (mut app, _events) = test_app();
        let flow = start_progress(&mut app);
        handle_app_event(MatuiEvent::QrLoginSyncing(flow), &mut app);
        app.open_popup(Popup::Help(Help::default()));

        handle_app_event(MatuiEvent::QrLoginDone, &mut app);
        handle_app_event(MatuiEvent::Withdraw(flow), &mut app);

        app.close_popup();
        assert!(app.popup.is_none());
    }

    #[tokio::test]
    async fn completing_replaced_progress_leaves_the_notice_alone() {
        let (mut app, _events) = test_app();
        let working = start_progress(&mut app);
        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);

        handle_app_event(MatuiEvent::Withdraw(working), &mut app);

        assert!(matches!(app.popup, Some(Popup::Error(_))));
    }

    #[tokio::test]
    async fn a_notice_replaces_progress() {
        let (mut app, _events) = test_app();
        start_progress(&mut app);

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);

        assert!(matches!(app.popup, Some(Popup::Error(_))));
        assert!(app.waiting.is_empty());
    }

    #[tokio::test]
    async fn queued_progress_gives_way_to_a_notice_behind_it() {
        let (mut app, _events) = test_app();
        app.open_popup(Popup::Search(Search::default()));

        // work that failed sends its error before its completion
        start_progress(&mut app);
        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);

        app.close_popup();
        assert!(matches!(app.popup, Some(Popup::Error(_))));
        assert!(app.waiting.is_empty());
    }

    /// An app looking at a room with this message, drawn in a terminal.
    async fn app_showing(body: &str) -> (MatrixMockServer, App, Terminal<TestBackend>) {
        let (server, client, room) = joined().await;
        let (mut app, events) = test_app();
        app.matrix.set_client(client.clone());
        app.matrix.add_room(room.clone()).await;
        tokio::task::block_in_place(|| app.select_room(room));

        sync(
            &server,
            &client,
            vec![text_event("$text:example.org", 1000, body)],
        )
        .await;

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                while let Ok(event) = events.try_recv() {
                    if let Event::Matui(event) = event {
                        handle_app_event(event, &mut app);
                    }
                }

                let frame = terminal.draw(|f| app.render(f)).unwrap();
                let shown = format!("{:?}", frame.buffer).contains(body);

                if shown {
                    return;
                }

                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the message never showed");

        (server, app, terminal)
    }

    /// Drag across the text, and whether it's highlighted after a draw.
    fn drag_across(app: &mut App, terminal: &mut Terminal<TestBackend>, text: &str) -> bool {
        let buf = terminal.backend().buffer();
        let (from, to) = (at(buf, text), end(buf, text));

        handle_mouse_event(mouse_press(from), app);
        handle_mouse_event(drag_to(to), app);

        terminal.draw(|f| app.render(f)).unwrap();
        highlighted(terminal.backend().buffer(), text)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_mouse_reaches_the_chat_under_progress_but_no_other_popup() {
        let (_server, mut app, mut terminal) = app_showing("hello world").await;

        handle_app_event(MatuiEvent::Error("oops".to_string()), &mut app);
        assert!(!drag_across(&mut app, &mut terminal, "world"));

        app.close_popup();
        start_progress(&mut app);
        assert!(drag_across(&mut app, &mut terminal, "world"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_mouse_doesnt_reach_the_chat_under_the_reaction_picker() {
        let (_server, mut app, mut terminal) = app_showing("hello world").await;
        let key = KeyEvent::from(KeyCode::Char('r'));

        handle_key_event(key, &mut app, &EventHandler::without_terminal()).unwrap();
        assert!(app.focused().unwrap().reacting());

        assert!(!drag_across(&mut app, &mut terminal, "world"));
    }

    #[tokio::test]
    async fn search_sends_on_the_apps_channel() {
        let (mut app, events) = test_app();
        app.open_popup(Popup::Search(Search::default()));

        let Some(Popup::Search(search)) = app.popup.as_mut() else {
            unreachable!()
        };

        let key = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        let EventResult::Consumed(f) = search.key_event(&key) else {
            panic!("search ignored a key");
        };
        f(&mut app);

        assert!(matches!(
            events.try_recv(),
            Ok(Event::Matui(MatuiEvent::Search(term))) if term == "a"
        ));
    }

    /// The top header row of the focused chat, as drawn.
    fn header_text(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        let frame = terminal.draw(|f| app.render(f)).unwrap();
        let buf = frame.buffer;
        (0..3)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol())
            .collect()
    }

    /// Send a key to the app via `block_in_place` so sync store calls work inside
    /// multi-threaded tokio tests.
    fn send_key(app: &mut App, key: KeyEvent) {
        let handler = EventHandler::without_terminal();
        tokio::task::block_in_place(|| handle_key_event(key, app, &handler).unwrap());
    }

    fn type_keys(app: &mut App, text: &str) {
        for c in text.chars() {
            send_key(app, KeyEvent::from(KeyCode::Char(c)));
        }
    }

    fn compose_text(app: &App) -> &str {
        match &app.popup {
            Some(Popup::Compose(c)) => c.text(),
            _ => panic!("expected Compose popup"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compose_saves_loads_and_clears_drafts() {
        let (server, mut app, mut terminal) = app_showing("hello world").await;
        server
            .mock_room_send()
            .ok(matrix_sdk::ruma::owned_event_id!("$sent:example.org"))
            .mount()
            .await;

        assert!(!header_text(&mut app, &mut terminal).contains("[draft] "));

        // Typing and pressing Esc saves the draft and marks the chat header
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        type_keys(&mut app, "half written ");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));

        assert!(app.popup.is_none());
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));

        // Pressing i restores the draft verbatim (including trailing space)
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "half written ");

        // Ctrl+U then Esc clears the saved draft and header indicator
        send_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));

        assert!(app.popup.is_none());
        assert!(!header_text(&mut app, &mut terminal).contains("[draft] "));

        // @ seeds "@" when no draft exists
        send_key(&mut app, KeyEvent::from(KeyCode::Char('@')));
        assert_eq!(compose_text(&app), "@");
        send_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        type_keys(&mut app, "existing draft");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));

        // @ loads the existing draft without adding "@"
        send_key(&mut app, KeyEvent::from(KeyCode::Char('@')));
        assert_eq!(compose_text(&app), "existing draft");

        // Ctrl+U then Enter clears the draft without sending
        send_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        send_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(!header_text(&mut app, &mut terminal).contains("[draft] "));

        // Saving a draft and then sending it with Enter clears the draft
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        type_keys(&mut app, "ship it");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));

        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "ship it");
        send_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(!header_text(&mut app, &mut terminal).contains("[draft] "));

        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compose_drafts_are_separate_per_thread_and_survive_reopening() {
        let (_server, mut app, mut terminal) = app_showing("thread root").await;
        let room = app.current_room().unwrap();

        // Save a draft in the main room
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        type_keys(&mut app, "room draft");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));

        // Open a thread on the message: thread has no draft of its own yet
        send_key(&mut app, KeyEvent::from(KeyCode::Char('T')));
        assert!(!header_text(&mut app, &mut terminal).contains("[draft] "));

        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "");
        type_keys(&mut app, "thread draft");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] Thread from:"));

        // Closing the thread returns to the room with its own draft intact
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "room draft");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));

        // Reopening the thread loads its [draft] header and text immediately
        send_key(&mut app, KeyEvent::from(KeyCode::Char('T')));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] Thread from:"));
        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        assert_eq!(compose_text(&app), "thread draft");
        send_key(&mut app, KeyEvent::from(KeyCode::Esc));

        // Reopening the room from scratch loads its [draft] header immediately
        app.close_room();
        app.close_popup();
        tokio::task::block_in_place(|| app.select_room(room));
        assert!(header_text(&mut app, &mut terminal).contains("[draft] "));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ctrl_c_in_compose_quits_without_saving_draft() {
        let (_server, mut app, _terminal) = app_showing("hello world").await;

        send_key(&mut app, KeyEvent::from(KeyCode::Char('i')));
        type_keys(&mut app, "unsaved");
        send_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        );

        assert!(!app.running);
        let room = app.current_room().unwrap();
        assert_eq!(room.load_composer_draft(None).await.unwrap(), None);
    }

    /// Two threads, the older one with a two-line root, and one whose root
    /// can't be decrypted.
    async fn mock_threads(server: &MatrixMockServer) {
        let f = EventFactory::new()
            .room(room_id!("!room:localhost"))
            .sender(user_id!("@alice:localhost"));

        let thread = |root: &str, body: &str, ts: u64, reply: &str, reply_ts: u64| {
            let root = EventId::parse(root).unwrap();
            let latest = f
                .text_msg(reply)
                .sender(user_id!("@bob:localhost"))
                .in_thread(&root, &root)
                .server_ts(reply_ts)
                .into_raw();

            f.text_msg(body)
                .event_id(&root)
                .server_ts(ts)
                .with_bundled_thread_summary(latest, 1, false)
                .into_raw_timeline()
        };

        let hidden = f
            .encrypted("ciphertext", "key", "DEVICE", "session")
            .event_id(event_id!("$hidden:localhost"))
            .server_ts(500)
            .into_raw_timeline();

        server
            .mock_room_threads()
            .ok(
                vec![
                    thread(
                        "$lunch:localhost",
                        "Lunch on Friday\nat noon",
                        1000,
                        "I'm in",
                        2000,
                    ),
                    hidden,
                    thread("$kernel:localhost", "New kernel?", 1500, "works here", 3000),
                ],
                None,
            )
            .mount()
            .await;
    }

    /// Press t in the open chat, and handle what comes back until its
    /// progress popup is withdrawn.
    fn list_threads(app: &mut App, events: &Receiver<Event>) {
        send_key(app, KeyEvent::from(KeyCode::Char('t')));

        tokio::task::block_in_place(|| {
            let mut progress = None;

            loop {
                let Event::Matui(event) = events.recv_timeout(Duration::from_secs(5)).unwrap()
                else {
                    continue;
                };

                let done = match &event {
                    MatuiEvent::ProgressStarted(id, ..) => {
                        progress = Some(*id);
                        false
                    }
                    MatuiEvent::Withdraw(id) => progress == Some(*id),
                    _ => false,
                };

                handle_app_event(event, app);

                if done {
                    return;
                }
            }
        });
    }

    /// The thread list's rows, each as its title and preview.
    fn thread_rows(app: &App) -> Vec<(Option<String>, Option<String>)> {
        let Some(Popup::Threads(threads)) = &app.popup else {
            panic!("the thread list isn't open");
        };

        threads
            .shown()
            .into_iter()
            .map(|t| (t.title.clone(), t.last_message.clone()))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn t_lists_threads_newest_reply_first() {
        let (server, _client, mut app, room, events) = app_with_room().await;
        mock_threads(&server).await;
        tokio::task::block_in_place(|| app.select_room(room));

        list_threads(&mut app, &events);

        assert_eq!(
            thread_rows(&app),
            vec![
                (Some("New kernel?".into()), Some("works here".into())),
                (Some("Lunch on Friday".into()), Some("I'm in".into())),
                (None, None),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_thread_list_searches_roots_and_opens_one() {
        let (server, _client, mut app, room, events) = app_with_room().await;
        mock_threads(&server).await;
        tokio::task::block_in_place(|| app.select_room(room));
        list_threads(&mut app, &events);

        // the reply's text doesn't match, but the root's does
        type_keys(&mut app, "works");
        assert!(thread_rows(&app).is_empty());

        press(&mut app, &[KeyCode::Backspace; 5]);
        type_keys(&mut app, "LUNCH");
        assert_eq!(thread_rows(&app).len(), 1);

        tokio::task::block_in_place(|| press(&mut app, &[KeyCode::Enter]));

        assert!(app.popup.is_none());
        let view = app.view.as_ref().unwrap();
        let root = view.thread.as_ref().and_then(Chat::thread_root);
        assert_eq!(root, Some(event_id!("$lunch:localhost")));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_open_thread_lists_last() {
        let (server, _client, mut app, room, events) = app_with_room().await;
        mock_threads(&server).await;
        let root = event_id!("$kernel:localhost");
        tokio::task::block_in_place(|| app.select_thread(room, root.to_owned()));

        list_threads(&mut app, &events);

        let rows = thread_rows(&app);
        assert_eq!(rows.last().unwrap().0.as_deref(), Some("New kernel?"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_without_threads_says_so() {
        let (server, _client, mut app, room, events) = app_with_room().await;
        server.mock_room_threads().ok(vec![], None).mount().await;
        tokio::task::block_in_place(|| app.select_room(room));

        list_threads(&mut app, &events);

        assert!(matches!(app.popup, Some(Popup::Error(_))));
    }
}
