use anyhow::{Context, bail};
#[cfg(target_os = "linux")]
use ashpd::{
    PortalError,
    desktop::{ResponseError, file_chooser::SelectedFiles},
};
use crossterm::{
    event::{DisableMouseCapture, EnableBracketedPaste, EnableFocusChange, EnableMouseCapture},
    execute,
};
use lazy_static::lazy_static;
use log::error;
use matrix_sdk::media::MediaFileHandle;
#[cfg(not(target_os = "linux"))]
use native_dialog::DialogBuilder;
use regex::Regex;
use std::env::var;
use std::fs;
use std::io::stdout;
use std::path::PathBuf;
use std::process::Command;
use tempfile::Builder;
use tokio::runtime::Handle;
use url::Url;

use crate::event::{Event, EventHandler};
use crate::matrix::Matrix;
use crate::settings::clean_vim;
use matrix_sdk::Room;

lazy_static! {
    static ref FILE_RE: Regex = Regex::new(r"-([0-9]+)(\.|$)").unwrap();
}

#[cfg(target_os = "linux")]
pub fn get_file_paths(handle: &Handle) -> anyhow::Result<Vec<PathBuf>> {
    let home = dirs::home_dir().context("no home directory")?;

    let files = handle.block_on(async {
        SelectedFiles::open_file()
            .title("Upload files")
            .accept_label("Upload")
            .multiple(true)
            .current_folder(home)?
            .send()
            .await?
            .response()
    });

    match files {
        Ok(files) => files.uris().iter().map(file_uri_to_path).collect(),
        // Some portal backends report an empty/cancelled picker as `Other`.
        Err(ashpd::Error::Response(ResponseError::Cancelled | ResponseError::Other))
        | Err(ashpd::Error::Portal(PortalError::Cancelled(_))) => Ok(vec![]),
        Err(err) => Err(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn file_uri_to_path(uri: &ashpd::Uri) -> anyhow::Result<PathBuf> {
    let url = Url::parse(uri.as_str()).with_context(|| format!("invalid file URI: {uri}"))?;

    if url.scheme() != "file" {
        bail!("portal returned non-file URI: {uri}");
    }

    url.to_file_path()
        .map_err(|_| anyhow::anyhow!("portal returned invalid file URI: {uri}"))
}

#[cfg(not(target_os = "linux"))]
pub fn get_file_paths(_handle: &Handle) -> anyhow::Result<Vec<PathBuf>> {
    let home = dirs::home_dir().context("no home directory")?;

    let path = DialogBuilder::file()
        .set_location(home.as_path())
        .open_multiple_file()
        .show()?;

    Ok(path)
}

pub fn pasted_file_paths(value: &str) -> Vec<PathBuf> {
    value
        .lines()
        .filter_map(|value| {
            let value = value.trim();

            if value.is_empty() || value.starts_with('#') {
                return None;
            }

            let value = if value.len() >= 2
                && ((value.starts_with('\'') && value.ends_with('\''))
                    || (value.starts_with('"') && value.ends_with('"')))
            {
                &value[1..value.len() - 1]
            } else {
                value
            };

            let path = if value.starts_with("file:") {
                Url::parse(value).ok()?.to_file_path().ok()?
            } else {
                PathBuf::from(value)
            };

            (path.is_absolute() && path.is_file()).then_some(path)
        })
        .collect()
}

pub fn spawn_editor(
    handler: &EventHandler,
    matrix: Option<(&Matrix, Room)>,
    existing: Option<&str>,
    suffix: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let mut send = None;

    if let Some((m, r)) = matrix.as_ref() {
        send = Some(m.begin_typing(r.clone()));
    }

    handler.park();

    // an editor that doesn't use the mouse would read the reports as input
    let _ = execute!(stdout(), DisableMouseCapture);

    let result = get_text(existing, suffix);

    // External editors can change terminal modes too. Neovim, for example,
    // enables focus reporting while it runs and disables it again on exit, so
    // restore our own modes before the event handler resumes.
    let _ = execute!(
        stdout(),
        EnableFocusChange,
        EnableBracketedPaste,
        EnableMouseCapture
    );

    handler.unpark();

    if let Some((m, r)) = matrix
        && let Some(send) = send
    {
        m.end_typing(r, send);
    }

    // make sure we redraw the whole app when we come back
    let _ = handler.sender().send(Event::Redraw);

    result
}

pub fn get_text(existing: Option<&str>, suffix: Option<&str>) -> anyhow::Result<Option<String>> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| var(name).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or("vi".to_string());

    // the first word, without any arguments
    let program = editor.split_whitespace().next().unwrap_or_default();

    let tmpfile = Builder::new().suffix(".md").tempfile()?;

    let mut to_write = "".to_string();

    if let Some(str) = existing {
        to_write = str.to_string();
    }

    if let Some(str) = suffix {
        to_write = format!("{}\n\n{}\n", to_write, str);
    }

    if !to_write.trim().is_empty() {
        std::fs::write(&tmpfile, to_write)?;
    }

    let mut command = Command::new("sh");
    command.arg("-c").arg(format!("{editor} \"$@\"")).arg("sh");

    // xterm1 is a terminfo that explicitly ignores the alternate screen,
    // which is great for us, because an editor forcing us back to the
    // main screen is not at all ideal
    command.env("TERM", "xterm1");
    command.env("MATUI_EDITOR", "1");

    // set up vim just right, if that's what we're using
    if program.ends_with("vim") || program.ends_with("vi") {
        if clean_vim() {
            command.arg("--clean");
        }

        if existing.is_none() || existing.unwrap().is_empty() {
            // open in insert mode
            command.arg("+star");
        }

        // turn on word wrap and spellcheck
        command.arg("-c");
        command.arg("set wrap linebreak nolist spell");
    }

    let status = command.arg(tmpfile.path()).status()?;

    if !status.success() {
        bail!("Invalid status code.")
    }

    let mut contents = fs::read_to_string(tmpfile.path())?;

    if let Some(str) = suffix {
        contents = contents.replace(str, "");
    }

    // This should survive through read_to_string, but let's be sure.
    drop(tmpfile);

    if contents.trim().is_empty() {
        return Ok(None);
    }

    Ok(Some(contents.trim().to_string()))
}

pub fn view_file(handle: MediaFileHandle) -> anyhow::Result<()> {
    open::that(handle.path())?;

    // xdg-open often returns immediately, so if we drop the handle now,
    // the temporary file is deleted before the viewer can open it.
    std::thread::sleep(std::time::Duration::from_secs(5));

    Ok(())
}

/// Save the downloaded attachment where the user picks, under its own name
/// to start. `None` when they cancel.
pub async fn save_file(
    handle: MediaFileHandle,
    file_name: &str,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(destination) = save_path("Save attachment", file_name).await? else {
        return Ok(None);
    };

    tokio::fs::copy(handle.path(), &destination).await?;
    Ok(Some(destination))
}

/// Save the text where the user picks, under this name to start. `None`
/// when they cancel.
pub async fn save_text(text: &str, file_name: &str) -> anyhow::Result<Option<PathBuf>> {
    let Some(destination) = save_path("Save room", file_name).await? else {
        return Ok(None);
    };

    tokio::fs::write(&destination, text).await?;
    Ok(Some(destination))
}

/// Where the user wants to save a file, starting in their downloads.
#[cfg(target_os = "linux")]
async fn save_path(title: &str, file_name: &str) -> anyhow::Result<Option<PathBuf>> {
    let file_name = safe_file_name(file_name);
    let mut request = SelectedFiles::save_file()
        .title(title)
        .accept_label("Save")
        .current_name(file_name.as_str());

    if let Some(download_dir) = dirs::download_dir() {
        request = request.current_folder::<PathBuf>(Some(download_dir))?;
    }

    let files = request.send().await?.response();

    let files = match files {
        Ok(files) => files,
        Err(ashpd::Error::Response(ResponseError::Cancelled | ResponseError::Other))
        | Err(ashpd::Error::Portal(PortalError::Cancelled(_))) => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    files
        .uris()
        .first()
        .context("portal returned no save location")
        .and_then(file_uri_to_path)
        .map(Some)
}

/// A new file in the user's downloads.
#[cfg(not(target_os = "linux"))]
async fn save_path(_title: &str, file_name: &str) -> anyhow::Result<Option<PathBuf>> {
    let mut destination = dirs::download_dir().context("no download directory")?;
    destination.push(safe_file_name(file_name));
    Ok(Some(make_unique(destination)))
}

fn safe_file_name(file_name: &str) -> String {
    let name = file_name
        .trim_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|ch| if ch.is_control() { '_' } else { ch })
        .collect::<String>();

    match name.trim() {
        "" | "." | ".." => "attachment".to_string(),
        trimmed => trimmed.to_string(),
    }
}

pub fn make_unique(mut path: PathBuf) -> PathBuf {
    loop {
        if !path.exists() {
            return path;
        }

        path.set_file_name(next_file_name(
            path.file_name().expect("no file name").to_str().unwrap(),
        ));
    }
}

fn next_file_name(og: &str) -> String {
    // if there's already a version, increment
    if let Some(cap) = FILE_RE.captures_iter(og).next()
        && let Ok(version) = cap[1].parse::<usize>()
    {
        let replacement = format!("-{}$2", version + 1);
        return FILE_RE.replace(og, replacement).to_string();
    }

    // if there's an extension, start a new version just before
    if og.contains('.') {
        let reversed: String = og.chars().rev().collect();
        let replaced = reversed.replacen('.', ".1-", 1);
        return replaced.chars().rev().collect();
    }

    // otherwise, just throw it on the end
    format!("{}-1", og)
}

pub fn view_text(text: &str) {
    for link in crate::selection::links(text) {
        let url = &text[link];

        if let Err(e) = open::that_detached(url) {
            error!("could not open link: {} {}", url, e);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn send_notification(summary: &str, body: &str, image: Option<Vec<u8>>) -> anyhow::Result<()> {
    use image::imageops::FilterType;
    use notify_rust::Hint;
    use std::io::Cursor;

    if let Some(img) = image {
        let data = Cursor::new(img);
        let reader = image::ImageReader::new(data).with_guessed_format()?;

        let img = reader
            .decode()?
            .resize_to_fill(250, 250, FilterType::Lanczos3);

        notify_rust::Notification::new()
            .summary(summary)
            .body(body)
            .hint(Hint::ImageData(notify_rust::Image::try_from(img)?))
            .show()?;
    } else {
        notify_rust::Notification::new().body(body).show()?;
    }

    Ok(())
}

#[cfg(target_os = "macos")]
pub fn send_notification(summary: &str, body: &str, _image: Option<Vec<u8>>) -> anyhow::Result<()> {
    notify_rust::Notification::new()
        .summary(summary)
        .body(body)
        .show()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pasted_file_paths() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first file.txt");
        let second = directory.path().join("second.txt");
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();

        let second_uri = Url::from_file_path(&second).unwrap();
        let pasted = format!("'{}'\n{}", first.display(), second_uri);

        assert_eq!(pasted_file_paths(&pasted), vec![first, second]);
        assert!(pasted_file_paths("Cargo.toml").is_empty());
    }

    #[test]
    fn test_next_file_first() {
        assert_eq!(next_file_name("image.jpg"), "image-1.jpg");
    }

    #[test]
    fn test_next_file_second() {
        assert_eq!(next_file_name("image-1.jpg"), "image-2.jpg");
    }

    #[test]
    fn test_next_file_too_many() {
        assert_eq!(next_file_name("image-375.jpg"), "image-376.jpg");
    }

    #[test]
    fn test_next_no_ext() {
        assert_eq!(next_file_name("image"), "image-1");
        assert_eq!(next_file_name("image-42"), "image-43");
    }

    #[test]
    fn test_safe_file_name() {
        assert_eq!(safe_file_name("image.jpg"), "image.jpg");
        assert_eq!(safe_file_name("../../evil.jpg"), "evil.jpg");
        assert_eq!(safe_file_name("/tmp/evil.jpg"), "evil.jpg");
        assert_eq!(safe_file_name(".."), "attachment");
        assert_eq!(safe_file_name(""), "attachment");
    }

    #[test]
    fn test_safe_file_name_windows_separator() {
        assert_eq!(safe_file_name(r"..\evil.jpg"), "evil.jpg");
    }
}
