use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::time::Duration;

use chrono::{DateTime, Local, Months, NaiveDate, TimeDelta, TimeZone};
use log::error;
use matrix_sdk::room::{Room, RoomMember};
use matrix_sdk::ruma::events::room::message::MessageType::Emote;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, UserId};
use matrix_sdk::{EncryptionState, RoomMemberships};
use matrix_sdk_ui::Timeline;
use matrix_sdk_ui::timeline::{MsgLikeKind, RoomExt, TimelineFocus};

use super::timeline::lost_connection;
use super::{Matrix, Notice};
use crate::handler::MatuiEvent;
use crate::matrix::username::Username;
use crate::spawn::save_text;
use crate::widgets::message::{Message, local_time};

/// Events to ask for in each page back.
const PAGE: u16 = 100;

/// How long to wait out a lost connection before paging again.
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// How often to check whether keys have come for messages we can't decrypt.
const DECRYPT_CHECK: Duration = Duration::from_secs(2);

/// How many checks in a row with no new message decrypted before giving up
/// on the rest.
const DECRYPT_PATIENCE: u32 = 3;

pub const USAGE: &str = "Usage: :download [12h, 30d, 2w, 1y, or 2026-01-01]";

/// When a download should go back to: `None` for the whole room, from no
/// argument; a number of hours, days, weeks, or years back from now; or the
/// start of a day, as YYYY-MM-DD.
pub fn parse_since(arg: &str, now: DateTime<Local>) -> Result<Option<DateTime<Local>>, String> {
    let arg = arg.trim();

    if arg.is_empty() {
        return Ok(None);
    }

    if let Ok(date) = NaiveDate::parse_from_str(arg, "%Y-%m-%d") {
        let midnight = date.and_hms_opt(0, 0, 0).expect("midnight is a time");

        return Local
            .from_local_datetime(&midnight)
            .earliest()
            .map(Some)
            .ok_or_else(|| format!("No midnight on {date} here."));
    }

    let unit_at = arg.len().saturating_sub(1);
    let (count, unit) = arg.split_at(arg.floor_char_boundary(unit_at));

    let count = match count.parse::<u32>() {
        Ok(count) if count > 0 => count,
        _ => return Err(USAGE.to_string()),
    };

    let back = |delta: Option<TimeDelta>| delta.and_then(|delta| now.checked_sub_signed(delta));

    let since = match unit {
        "h" => back(TimeDelta::try_hours(count.into())),
        "d" => back(TimeDelta::try_days(count.into())),
        "w" => back(TimeDelta::try_weeks(count.into())),
        // by the calendar, in UTC, which has no hours that DST skips
        "y" => count
            .checked_mul(12)
            .and_then(|months| now.naive_utc().checked_sub_months(Months::new(months)))
            .map(|since| Local.from_utc_datetime(&since)),
        _ => None,
    };

    since.map(Some).ok_or_else(|| USAGE.to_string())
}

impl Matrix {
    /// Page the room back to `since`, or its start, and save its messages,
    /// threads and all, as text where the user picks.
    pub fn download_room(&self, room: Room, since: Option<DateTime<Local>>) {
        let matrix = self.clone();

        self.spawn(async move {
            let progress = matrix.progress("Downloading the room.", 0);

            let name = match room.display_name().await {
                Ok(name) => name.to_string(),
                Err(_) => room.room_id().to_string(),
            };

            let text = match load(&matrix, &room, &name, since, &progress).await {
                Ok(text) => text,
                Err(err) => {
                    matrix.send(MatuiEvent::Error(err.to_string()));
                    return;
                }
            };

            drop(progress);

            let file_name = format!("{} {}.txt", name, Local::now().format("%Y-%m-%d"));

            match save_text(&text, &file_name).await {
                Err(err) => matrix.send(MatuiEvent::Error(err.to_string())),
                Ok(None) => {}
                Ok(Some(path)) => matrix.send(MatuiEvent::Confirm(
                    "Download Complete".to_string(),
                    format!("Saved to {}", path.display()),
                )),
            }
        });
    }
}

/// The room's transcript, back to `since`.
async fn load(
    matrix: &Matrix,
    room: &Room,
    name: &str,
    since: Option<DateTime<Local>>,
    progress: &Notice,
) -> anyhow::Result<String> {
    // every key the backup has for the room, in one request, so the pages
    // decrypt as they come; left to the SDK, it fetches a key at a time after
    // each message fails, which can take longer than we wait
    // a room whose state hasn't loaded may be encrypted too
    if !matches!(room.encryption_state(), EncryptionState::NotEncrypted) {
        matrix.update_progress(progress, "Fetching keys from backup.");

        let backups = matrix.client().encryption().backups();

        if let Err(err) = backups.download_room_keys_for_room(room.room_id()).await {
            error!("could not fetch the room's keys from backup: {}", err);
        }
    }

    // threads' messages too, so they can go under their roots
    let focus = TimelineFocus::Live {
        hide_threaded_events: false,
    };

    let timeline = room.timeline_builder().with_focus(focus).build().await?;
    let cutoff = since.and_then(|s| MilliSecondsSinceUnixEpoch::from_system_time(s.into()));

    page_back(matrix, &timeline, cutoff, progress).await?;
    wait_for_keys(matrix, &timeline, progress).await;

    let members = room.members(RoomMemberships::all()).await?;

    let mut messages: Vec<Message> = timeline
        .items()
        .await
        .iter()
        .filter_map(|item| item.as_event())
        .filter(|event| cutoff.is_none_or(|cutoff| event.timestamp() >= cutoff))
        .filter_map(Message::from_item)
        .filter(|message| message.event_id().is_some())
        .collect();

    name_senders(&mut messages, &members);

    Ok(transcript(name, &messages, since, Local::now()))
}

/// Give senders, and the people who reacted, their names in the room.
/// Looked up in a map, since a whole room can have many messages and many
/// members, too many to match each against each.
fn name_senders(messages: &mut [Message], members: &[RoomMember]) {
    let names: HashMap<&UserId, &str> = members
        .iter()
        .filter_map(|m| Some((m.user_id(), m.display_name()?)))
        .collect();

    let name = |user: &mut Username| {
        user.display_name = names.get(&*user.id).map(|name| name.to_string());
    };

    for message in messages {
        name(&mut message.sender);

        for reaction in &mut message.reactions {
            reaction.senders.iter_mut().for_each(name);
        }
    }
}

/// Page back until the timeline has an event from before the cutoff, or
/// reaches the room's start.
async fn page_back(
    matrix: &Matrix,
    timeline: &Timeline,
    cutoff: Option<MilliSecondsSinceUnixEpoch>,
    progress: &Notice,
) -> anyhow::Result<()> {
    loop {
        let items = timeline.items().await;
        let mut events = items.iter().filter_map(|item| item.as_event());
        let oldest = events.next().map(|event| event.timestamp());

        if let Some(oldest) = oldest {
            let text = format!(
                "Downloading {} events, back to {}.",
                events.count() + 1,
                local_time(oldest).format("%Y-%m-%d")
            );

            matrix.update_progress(progress, &text);
        }

        if cutoff.is_some_and(|cutoff| oldest.is_some_and(|oldest| oldest < cutoff)) {
            return Ok(());
        }

        match timeline.paginate_backwards(PAGE).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            // a lost connection comes back by itself, so wait it out
            Err(err) if lost_connection(&err) => {
                error!("could not page back to download, retrying: {}", err);
                tokio::time::sleep(RETRY_DELAY).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// Give the keys for messages we couldn't decrypt time to come in from the
/// backup, for as long as they keep coming.
async fn wait_for_keys(matrix: &Matrix, timeline: &Timeline, progress: &Notice) {
    let mut left = undecrypted(timeline).await;
    let mut quiet = 0;

    while left > 0 && quiet < DECRYPT_PATIENCE {
        matrix.update_progress(progress, &format!("Decrypting: {left} messages left."));
        tokio::time::sleep(DECRYPT_CHECK).await;

        let now = undecrypted(timeline).await;
        quiet = if now < left { 0 } else { quiet + 1 };
        left = now;
    }
}

async fn undecrypted(timeline: &Timeline) -> usize {
    timeline
        .items()
        .await
        .iter()
        .filter_map(|item| item.as_event()?.content().as_msglike())
        .filter(|msglike| matches!(msglike.kind, MsgLikeKind::UnableToDecrypt(_)))
        .count()
}

/// The messages as plain text, oldest first, each thread's replies under its
/// root.
pub fn transcript(
    name: &str,
    messages: &[Message],
    since: Option<DateTime<Local>>,
    now: DateTime<Local>,
) -> String {
    let by_id: HashMap<&OwnedEventId, &Message> = messages
        .iter()
        .filter_map(|m| Some((m.event_id()?, m)))
        .collect();

    let mut threads: HashMap<&OwnedEventId, Vec<&Message>> = HashMap::new();

    for message in messages {
        if let Some(root) = &message.thread_root {
            threads.entry(root).or_default().push(message);
        }
    }

    let range = match since {
        Some(since) => format!("since {}", since.format("%Y-%m-%d %H:%M")),
        None => "from the start of the room".to_string(),
    };

    let mut out = format!(
        "{name}\nDownloaded {}, with {} messages {range}.\n\n",
        now.format("%Y-%m-%d %H:%M"),
        messages.len()
    );

    // threads whose roots aren't here go where their first reply would
    let mut orphans: HashSet<&OwnedEventId> = HashSet::new();

    for message in messages {
        match &message.thread_root {
            None => {
                write_message(&mut out, message, &by_id, "");

                let replies = message.event_id().and_then(|id| threads.get(id));

                for reply in replies.into_iter().flatten() {
                    write_message(&mut out, reply, &by_id, "  ↳ ");
                }
            }
            Some(root) if by_id.contains_key(root) => {}
            Some(root) => {
                if orphans.insert(root) {
                    out.push_str("[a thread on an earlier message]\n");

                    for reply in &threads[root] {
                        write_message(&mut out, reply, &by_id, "  ↳ ");
                    }
                }
            }
        }
    }

    out
}

/// A line for the message, then its body's other lines and its reactions,
/// indented under it.
fn write_message(
    out: &mut String,
    message: &Message,
    by_id: &HashMap<&OwnedEventId, &Message>,
    prefix: &str,
) {
    let indent = " ".repeat(prefix.chars().count() + 4);
    let sent = local_time(message.sent).format("%Y-%m-%d %H:%M");

    let body = message.display();

    // the SDK has a thread's messages reply to the root, which goes
    // without saying under it
    let in_reply_to = message
        .in_reply_to
        .as_ref()
        .filter(|id| Some(*id) != message.thread_root.as_ref());

    let reply_to = match in_reply_to {
        Some(id) => match by_id.get(id) {
            Some(target) => format!(", replying to {} ({})", target.sender, quote(target)),
            None => ", replying to an earlier message".to_string(),
        },
        None => String::new(),
    };

    let mut lines = body.trim().lines();
    let first = lines.next().unwrap_or("");

    match &message.body {
        Emote(_) => write!(out, "{prefix}[{sent}] * {} {first}", message.sender),
        _ => write!(
            out,
            "{prefix}[{sent}] {}{reply_to}: {first}",
            message.sender
        ),
    }
    .expect("writing to a string");

    for line in lines {
        out.push('\n');
        out.push_str(&indent);
        out.push_str(line);
    }

    if message.edited {
        out.push_str(" (edited)");
    }

    out.push('\n');

    if !message.reactions.is_empty() {
        let reactions = message
            .reactions
            .iter()
            .map(|r| {
                let senders: Vec<String> = r.senders.iter().map(ToString::to_string).collect();
                format!("{} {}", r.body, senders.join(", "))
            })
            .collect::<Vec<_>>()
            .join("; ");

        writeln!(out, "{indent}Reactions: {reactions}").expect("writing to a string");
    }
}

/// The start of the message's first line, in quotes.
fn quote(message: &Message) -> String {
    const LENGTH: usize = 50;

    let line = message.display().trim().lines().next().unwrap_or("");

    if line.chars().count() > LENGTH {
        let start: String = line.chars().take(LENGTH).collect();
        format!("\"{}…\"", start.trim_end())
    } else {
        format!("\"{line}\"")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::chat::tests::joined;
    use crate::widgets::message::Reaction;
    use crate::widgets::message::tests::message as test_message;
    use crate::widgets::message::tests::{reply_event, text_event, thread_event};
    use matrix_sdk::ruma::exports::serde_json::{Value, json};
    use matrix_sdk::ruma::serde::Raw;
    use matrix_sdk::ruma::{room_id, user_id};
    use matrix_sdk::test_utils::mocks::RoomMessagesResponseTemplate;
    use matrix_sdk_test::JoinedRoomBuilder;
    use matrix_sdk_test::event_factory::EventFactory;
    use std::sync::mpsc::channel;
    use tokio::runtime::Handle;

    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 7, 14, 30, 0).unwrap()
    }

    #[test]
    fn since_is_the_whole_room_without_an_argument() {
        assert_eq!(parse_since("", now()), Ok(None));
    }

    #[test]
    fn since_goes_back_hours_days_weeks_and_years() {
        assert_eq!(
            parse_since("12h", now()),
            Ok(Some(Local.with_ymd_and_hms(2026, 12, 7, 2, 30, 0).unwrap()))
        );
        assert_eq!(
            parse_since("3d", now()),
            Ok(Some(
                Local.with_ymd_and_hms(2026, 12, 4, 14, 30, 0).unwrap()
            ))
        );
        assert_eq!(
            parse_since("2w", now()),
            Ok(Some(
                Local.with_ymd_and_hms(2026, 11, 23, 14, 30, 0).unwrap()
            ))
        );
        assert_eq!(
            parse_since("1y", now()),
            Ok(Some(
                Local.with_ymd_and_hms(2025, 12, 7, 14, 30, 0).unwrap()
            ))
        );
    }

    #[test]
    fn since_a_date_starts_at_midnight() {
        assert_eq!(
            parse_since("2026-01-01", now()),
            Ok(Some(Local.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()))
        );
    }

    #[test]
    fn since_rejects_anything_else() {
        // too far back to be a time is a mistake, not the whole room
        let too_far = ["9999999999d", "999999999y"];

        for arg in ["30", "d", "0d", "-3d", "3m", "3 days", "2026-13-01", "é"]
            .into_iter()
            .chain(too_far)
        {
            assert_eq!(parse_since(arg, now()), Err(USAGE.to_string()), "{arg}");
        }
    }

    // a message as the download sees it, with its relations
    fn message(event: Value) -> Message {
        let mut message = test_message(event.clone());
        let relates_to = &event["content"]["m.relates_to"];

        if relates_to["rel_type"] == "m.thread" {
            message.thread_root = relates_to["event_id"]
                .as_str()
                .map(|id| id.try_into().unwrap());
        }

        if relates_to["is_falling_back"] != json!(true) {
            message.in_reply_to = relates_to["m.in_reply_to"]["event_id"]
                .as_str()
                .map(|id| id.try_into().unwrap());
        }

        message
    }

    fn at(ts: u64) -> String {
        local_time(MilliSecondsSinceUnixEpoch(ts.try_into().unwrap()))
            .format("%Y-%m-%d %H:%M")
            .to_string()
    }

    fn body(text: &str) -> String {
        text.split_once("\n\n").unwrap().1.to_string()
    }

    #[test]
    fn transcripts_say_what_they_cover() {
        let messages = [message(text_event("$1", 1000, "hi"))];

        assert!(transcript("Room", &messages, None, now()).starts_with(
            "Room\nDownloaded 2026-12-07 14:30, with 1 messages from the start of the room.\n\n"
        ));

        let since = Local.with_ymd_and_hms(2026, 11, 7, 0, 0, 0).unwrap();

        assert!(
            transcript("Room", &messages, Some(since), now()).starts_with(
                "Room\nDownloaded 2026-12-07 14:30, with 1 messages since 2026-11-07 00:00.\n\n"
            )
        );
    }

    #[test]
    fn transcripts_indent_later_lines_and_mark_edits() {
        let mut edited = message(text_event("$1", 1000, "first\nsecond"));
        edited.edited = true;

        assert_eq!(
            body(&transcript("Room", &[edited], None, now())),
            format!(
                "[{}] @alice:example.org: first\n    second (edited)\n",
                at(1000)
            )
        );
    }

    #[test]
    // the SDK takes out reply fallbacks, so quotes left in a reply are the
    // sender's own
    fn transcripts_quote_what_replies_reply_to() {
        let messages = [
            message(text_event("$1", 1000, "a question")),
            message(reply_event("$2", 2000, "$1", "> keep this line\nan answer")),
            message(reply_event("$3", 3000, "$2", "thanks")),
            message(reply_event("$4", 4000, "$0", "to something older")),
        ];

        assert_eq!(
            body(&transcript("Room", &messages, None, now())),
            format!(
                "[{}] @alice:example.org: a question\n\
                 [{}] @bob:example.org, replying to @alice:example.org (\"a question\"): > keep this line\n\
                 \x20   an answer\n\
                 [{}] @bob:example.org, replying to @bob:example.org (\"> keep this line\"): thanks\n\
                 [{}] @bob:example.org, replying to an earlier message: to something older\n",
                at(1000),
                at(2000),
                at(3000),
                at(4000)
            )
        );
    }

    #[test]
    fn transcripts_put_threads_under_their_roots() {
        let messages = [
            message(text_event("$root", 1000, "the root")),
            message(text_event("$other", 2000, "elsewhere")),
            message(thread_event("$t1", 3000, "$root", None)),
            message(thread_event("$t2", 4000, "$gone", None)),
            message(thread_event("$t3", 5000, "$gone", None)),
        ];

        assert_eq!(
            body(&transcript("Room", &messages, None, now())),
            format!(
                "[{}] @alice:example.org: the root\n\
                 \x20 ↳ [{}] @alice:example.org: in the thread\n\
                 [{}] @alice:example.org: elsewhere\n\
                 [a thread on an earlier message]\n\
                 \x20 ↳ [{}] @alice:example.org: in the thread\n\
                 \x20 ↳ [{}] @alice:example.org: in the thread\n",
                at(1000),
                at(3000),
                at(2000),
                at(4000),
                at(5000)
            )
        );
    }

    #[test]
    fn transcripts_list_reactions() {
        let mut liked = message(text_event("$1", 1000, "news"));
        liked.reactions = vec![Reaction {
            body: "👍".to_string(),
            senders: vec![liked.sender.clone(), liked.sender.clone()],
        }];

        assert_eq!(
            body(&transcript("Room", &[liked], None, now())),
            format!(
                "[{}] @alice:example.org: news\n    Reactions: 👍 @alice:example.org, @alice:example.org\n",
                at(1000)
            )
        );
    }

    fn raw<T>(events: Vec<Value>) -> Vec<Raw<T>> {
        events
            .into_iter()
            .map(|e| Raw::new(&e).unwrap().cast_unchecked())
            .collect()
    }

    #[tokio::test]
    async fn downloads_page_back_only_as_far_as_asked() {
        let (server, client, room) = joined().await;
        let alice = user_id!("@alice:example.org");
        let member = EventFactory::new()
            .room(room_id!("!room:example.org"))
            .sender(alice)
            .member(alice)
            .display_name("Alice")
            .into_raw();
        server.mock_get_members().ok(vec![member]).mount().await;

        let pages = [
            (
                "p1",
                text_event("$2:example.org", 2_000_000, "two"),
                Some("p2"),
            ),
            (
                "p2",
                text_event("$1:example.org", 1_000_000, "one"),
                Some("p3"),
            ),
        ];

        for (from, event, end) in pages {
            let mut page = RoomMessagesResponseTemplate::default().events(raw(vec![event]));

            if let Some(end) = end {
                page = page.end_token(end);
            }

            server
                .mock_room_messages()
                .match_from(from)
                .ok(page)
                .mount()
                .await;
        }

        // past the cutoff, so it's never needed
        server
            .mock_room_messages()
            .match_from("p3")
            .ok(RoomMessagesResponseTemplate::default())
            .never()
            .mount()
            .await;

        let newest = JoinedRoomBuilder::new(room_id!("!room:example.org"))
            .set_timeline_limited()
            .set_timeline_prev_batch("p1")
            .add_timeline_bulk(raw(vec![
                text_event("$3:example.org", 3_000_000, "three"),
                thread_event("$4:example.org", 4_000_000, "$2:example.org", None),
            ]));
        server.sync_room(&client, newest).await;

        let (sender, _events) = channel();
        let matrix = Matrix::new(sender, Handle::current());
        matrix.set_client(client.clone());

        let since = local_time(MilliSecondsSinceUnixEpoch(1_500_000u32.into()));
        let text = load(&matrix, &room, "Room", Some(since), &matrix.notice())
            .await
            .unwrap();

        assert_eq!(
            body(&text),
            format!(
                "[{}] Alice: two\n\
                 \x20 ↳ [{}] Alice: in the thread\n\
                 [{}] Alice: three\n",
                at(2_000_000),
                at(4_000_000),
                at(3_000_000)
            )
        );
    }
}
