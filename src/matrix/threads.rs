use std::cmp::Reverse;

use matrix_sdk::room::Room;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId};
use matrix_sdk_ui::timeline::thread_list_service::{ThreadListItem, ThreadListItemEvent};
use matrix_sdk_ui::timeline::{Profile, ThreadListService, TimelineDetails};

use super::Matrix;
use crate::handler::MatuiEvent;
use crate::matrix::roomcache::describe;

/// A thread of a room, as the thread list shows it.
#[derive(Clone, Debug)]
pub struct Thread {
    pub room: Room,
    pub root: OwnedEventId,
    /// The first line of the root's text, if there's any to show.
    pub title: Option<String>,
    pub last_sender: Option<String>,
    pub last_message: Option<String>,
    /// When the latest reply was sent, or the root without one.
    pub last_ts: MilliSecondsSinceUnixEpoch,
}

impl Thread {
    fn new(room: &Room, item: ThreadListItem) -> Self {
        let latest = item.latest_event.as_ref();

        Thread {
            room: room.clone(),
            title: text(&item.root_event).and_then(|t| t.lines().next().map(ToOwned::to_owned)),
            last_sender: latest.map(sender_name),
            last_message: latest.and_then(text),
            last_ts: latest.unwrap_or(&item.root_event).timestamp,
            root: item.root_event.event_id,
        }
    }
}

fn text(event: &ThreadListItemEvent) -> Option<String> {
    let message = event.content.as_ref()?.as_message()?;
    Some(describe(message.msgtype()))
}

fn sender_name(event: &ThreadListItemEvent) -> String {
    match &event.sender_profile {
        TimelineDetails::Ready(Profile {
            display_name: Some(name),
            ..
        }) => name.clone(),
        _ => event.sender.to_string(),
    }
}

/// Newest activity first, with the open thread last, since it's not where
/// anyone wants to go.
fn sort_threads(threads: &mut Vec<Thread>, current: Option<&EventId>) {
    threads.sort_by_key(|t| Reverse(t.last_ts));

    if let Some(i) = threads.iter().position(|t| Some(&*t.root) == current) {
        let open = threads.remove(i);
        threads.push(open);
    }
}

impl Matrix {
    /// Show the room's threads, as of now; the list doesn't update.
    pub fn list_threads(&self, room: Room, current: Option<OwnedEventId>) {
        let matrix = self.clone();

        self.spawn(async move {
            let _progress = matrix.progress("Loading threads.", 500);

            // only the first page, which is plenty to find recent activity
            let service = ThreadListService::new(room.clone());

            if let Err(err) = service.paginate().await {
                matrix.send(MatuiEvent::Error(err.to_string()));
                return;
            }

            let mut threads: Vec<_> = service
                .items()
                .into_iter()
                .map(|item| Thread::new(&room, item))
                .collect();

            if threads.is_empty() {
                matrix.send(MatuiEvent::Error("No threads in this room.".to_string()));
                return;
            }

            sort_threads(&mut threads, current.as_deref());
            matrix.send(MatuiEvent::Threads(room, threads));
        });
    }
}
