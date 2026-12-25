//! The key map editor's Import and Export in a game's window: the desktop portal's file
//! chooser (`org.freedesktop.portal.FileChooser`) over the session bus, so the compositor needs
//! no toolkit of its own. The dialog is the desktop's, and it is asked on a thread of its own:
//! the windows keep drawing while it is open.

use std::collections::HashMap;
use std::path::PathBuf;

use dsa_host_core::key_map_windows::FileAsk;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedValue, Value};

use crate::devices::dbus::portal_request;

const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";

/// What the user's choice gave: the text of the profile to import, or nothing more to do.
pub type Imported = Box<dyn FnOnce(String) + Send>;

/// Asks the user for a file as `ask` says, on a thread of its own. An import reads the file
/// the user picked and hands its text to `imported`; an export writes the profile there.
/// `title` is the dialog's title.
pub fn ask(ask: FileAsk, title: String, imported: Imported, log: fn(&str)) {
    let spawned = std::thread::Builder::new()
        .name("dsa-key-map-file".into())
        .spawn(move || match run(&ask, &title) {
            Ok(None) => {}
            Ok(Some(path)) => match ask {
                FileAsk::Import => match std::fs::read_to_string(&path) {
                    Ok(text) => imported(text),
                    Err(why) => log(&format!("key map: reading {}: {why}", path.display())),
                },
                FileAsk::Export { text, .. } => {
                    if let Err(why) = std::fs::write(&path, text) {
                        log(&format!("key map: writing {}: {why}", path.display()));
                    }
                }
            },
            Err(why) => log(&format!("key map: the file chooser failed: {why}")),
        });
    if let Err(why) = spawned {
        log(&format!("key map: the file chooser could not start: {why}"));
    }
}

/// Opens the portal's dialog and waits for the user: the path chosen, or `None` when the
/// user closed it.
fn run(ask: &FileAsk, title: &str) -> Result<Option<PathBuf>, String> {
    let connection = Connection::session().map_err(|e| e.to_string())?;
    let token = format!("dsa_key_map_{}", std::process::id());
    // Only key map files are offered: `*.json`.
    let filters = vec![("DSA key map", vec![(0u32, "*.json")])];
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("modal", Value::from(true));
    options.insert("filters", Value::from(filters.clone()));
    let (method, name) = match ask {
        FileAsk::Import => ("OpenFile", None),
        FileAsk::Export { name, .. } => ("SaveFile", Some(name.clone())),
    };
    if let Some(name) = &name {
        options.insert("current_name", Value::from(name.as_str()));
    }
    let (code, results) = portal_request(&connection, FILE_CHOOSER, method, &token, |portal| {
        portal.call(method, &("", title, options))
    })?;
    match code {
        0 => Ok(chosen(&results)),
        1 => Ok(None),
        _ => Err(format!("{method} answered {code}")),
    }
}

/// The first file of the portal's answer, from its `uris`.
fn chosen(results: &HashMap<String, OwnedValue>) -> Option<PathBuf> {
    let uris = results.get("uris")?;
    let uris: Vec<String> = Vec::try_from(uris.try_clone().ok()?).ok()?;
    uris.first().and_then(|uri| uri_path(uri))
}

/// The local path a `file://` URI names, with its percent escapes undone.
pub fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // A host part, if any, ends at the first slash; the portal gives none or localhost.
    let path = &rest[rest.find('/')?..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_the_portals_file_uri_becomes_the_path_it_names() {
        assert_eq!(
            uri_path("file:///home/user/My%20Maps/%EA%B2%8C%EC%9E%84.json"),
            Some(PathBuf::from("/home/user/My Maps/게임.json"))
        );
        assert_eq!(
            uri_path("file://localhost/tmp/a.json"),
            Some(PathBuf::from("/tmp/a.json"))
        );
        assert_eq!(uri_path("https://example.com/a.json"), None);
    }
}
