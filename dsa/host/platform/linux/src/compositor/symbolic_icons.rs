//! The desktop's own symbolic icons for the title bar's key map buttons: each one looked up in
//! the user's icon theme as the freedesktop icon theme rules say (the theme GTK is set to,
//! then Adwaita, then hicolor), and drawn from its SVG by librsvg, which every GNOME desktop
//! has, into a coverage mask the band tints. Each icon is drawn once per size and kept.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use dsa_host_core::key_map_theme::TitleIcon;
use libloading::Library;

/// The icon names each button takes, the newest first: Adwaita renamed some over the years.
pub fn names(icon: TitleIcon) -> &'static [&'static str] {
    match icon {
        TitleIcon::Help => &["help-about-symbolic", "dialog-question-symbolic"],
        TitleIcon::Eye => &["view-reveal-symbolic", "eye-open-negative-filled-symbolic"],
        TitleIcon::Pen => &["document-edit-symbolic", "edit-symbolic"],
    }
}

/// The themes to look in, in order: GTK's setting, then Adwaita and hicolor.
fn themes() -> Vec<String> {
    let mut themes = Vec::new();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")));
    if let Some(config) = config {
        for gtk in ["gtk-4.0", "gtk-3.0"] {
            if let Some(name) = std::fs::read_to_string(config.join(gtk).join("settings.ini"))
                .ok()
                .as_deref()
                .and_then(setting_theme)
            {
                themes.push(name);
                break;
            }
        }
    }
    for fallback in ["Adwaita", "hicolor"] {
        if !themes.iter().any(|known| known == fallback) {
            themes.push(fallback.into());
        }
    }
    themes
}

/// `gtk-icon-theme-name` of a GTK `settings.ini`.
pub fn setting_theme(ini: &str) -> Option<String> {
    ini.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "gtk-icon-theme-name").then(|| value.trim().trim_matches('"').to_string())
    })
}

/// The folders icon themes are in: the user's, then `XDG_DATA_DIRS`'.
fn icon_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/share")))
    {
        roots.push(data.join("icons"));
    }
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(dirs.split(':').map(|dir| Path::new(dir).join("icons")));
    roots
}

/// The SVG of `name` in `theme` under `root`: any of its size folders' categories.
fn in_theme(root: &Path, theme: &str, name: &str) -> Option<PathBuf> {
    let file = format!("{name}.svg");
    let base = root.join(theme);
    // The scalable and symbolic folders first: they hold the SVGs.
    let mut sizes: Vec<PathBuf> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    sizes.sort_by_key(|path| {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        !matches!(name.as_deref(), Some("symbolic" | "scalable"))
    });
    for size in sizes {
        let Ok(categories) = std::fs::read_dir(&size) else {
            continue;
        };
        for category in categories.flatten() {
            let candidate = category.path().join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The file of `icon` in the user's icon theme, if any theme has it.
fn find(icon: TitleIcon) -> Option<PathBuf> {
    let roots = icon_roots();
    for theme in themes() {
        for name in names(icon) {
            for root in &roots {
                if let Some(found) = in_theme(root, &theme, name) {
                    return Some(found);
                }
            }
        }
    }
    None
}

#[repr(C)]
struct Rectangle {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// librsvg and cairo, loaded once.
struct Rsvg {
    _rsvg: Library,
    _cairo: Library,
    _gobject: Library,
    new_from_file: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
    render_document:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *const Rectangle, *mut *mut c_void) -> c_int,
    object_unref: unsafe extern "C" fn(*mut c_void),
    error_free: unsafe extern "C" fn(*mut c_void),
    image_surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void,
    surface_flush: unsafe extern "C" fn(*mut c_void),
    surface_destroy: unsafe extern "C" fn(*mut c_void),
    image_surface_get_data: unsafe extern "C" fn(*mut c_void) -> *mut u8,
    image_surface_get_stride: unsafe extern "C" fn(*mut c_void) -> c_int,
    create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
}

impl Rsvg {
    fn load() -> Result<Rsvg, String> {
        let open = |name: &str| {
            // SAFETY: librsvg, cairo and GLib run no code of their own that matters when loaded.
            unsafe { Library::new(name) }.map_err(|error| format!("cannot load {name}: {error}"))
        };
        let rsvg = open("librsvg-2.so.2")?;
        let cairo = open("libcairo.so.2")?;
        let gobject = open("libgobject-2.0.so.0")?;
        let glib = open("libglib-2.0.so.0")?;
        // SAFETY: each symbol is looked up with the type its library's header gives it.
        unsafe {
            macro_rules! symbol {
                ($library:ident, $name:literal) => {
                    *$library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|error| format!("{} is missing: {error}", $name))?
                };
            }
            let error_free = symbol!(glib, "g_error_free");
            Ok(Rsvg {
                new_from_file: symbol!(rsvg, "rsvg_handle_new_from_file"),
                render_document: symbol!(rsvg, "rsvg_handle_render_document"),
                object_unref: symbol!(gobject, "g_object_unref"),
                error_free,
                image_surface_create: symbol!(cairo, "cairo_image_surface_create"),
                surface_flush: symbol!(cairo, "cairo_surface_flush"),
                surface_destroy: symbol!(cairo, "cairo_surface_destroy"),
                image_surface_get_data: symbol!(cairo, "cairo_image_surface_get_data"),
                image_surface_get_stride: symbol!(cairo, "cairo_image_surface_get_stride"),
                create: symbol!(cairo, "cairo_create"),
                destroy: symbol!(cairo, "cairo_destroy"),
                _rsvg: rsvg,
                _cairo: cairo,
                _gobject: gobject,
            })
        }
    }

    /// `path`'s drawing on a `side` x `side` square, as coverage, one byte a pixel.
    fn coverage(&self, path: &Path, side: u32) -> Option<Vec<u8>> {
        const FORMAT_A8: c_int = 2;
        let file = CString::new(path.as_os_str().as_bytes()).ok()?;
        let side_i = c_int::try_from(side).ok()?;
        // SAFETY: the handle, surface and context are made, used and freed here, each with
        // its library's own calls; the surface's rows are read within its stride.
        unsafe {
            let mut error: *mut c_void = std::ptr::null_mut();
            let handle = (self.new_from_file)(file.as_ptr(), &mut error);
            if handle.is_null() {
                if !error.is_null() {
                    (self.error_free)(error);
                }
                return None;
            }
            let surface = (self.image_surface_create)(FORMAT_A8, side_i, side_i);
            let cr = (self.create)(surface);
            let viewport = Rectangle {
                x: 0.0,
                y: 0.0,
                width: f64::from(side),
                height: f64::from(side),
            };
            let drawn = (self.render_document)(handle, cr, &viewport, &mut error) != 0;
            if !error.is_null() {
                (self.error_free)(error);
            }
            (self.destroy)(cr);
            (self.object_unref)(handle);
            (self.surface_flush)(surface);
            let data = (self.image_surface_get_data)(surface);
            let stride = usize::try_from((self.image_surface_get_stride)(surface)).ok();
            let out = match (drawn, data.is_null(), stride) {
                (true, false, Some(stride)) => {
                    let side = side as usize;
                    let mut alpha = Vec::with_capacity(side * side);
                    for row in 0..side {
                        alpha.extend_from_slice(std::slice::from_raw_parts(
                            data.add(row * stride),
                            side,
                        ));
                    }
                    Some(alpha)
                }
                _ => None,
            };
            (self.surface_destroy)(surface);
            out
        }
    }
}

/// Each icon's coverage at each size it was drawn at; `None` where no theme has it.
type Drawn = HashMap<(TitleIcon, u32), Option<std::rc::Rc<Vec<u8>>>>;

thread_local! {
    static RSVG: Option<Rsvg> = Rsvg::load()
        .map_err(|why| crate::compositor::session::log(&format!("title bar icons: {why}")))
        .ok();
    /// Each icon's file, looked up once, and its coverage at each size it was drawn at.
    static FOUND: RefCell<HashMap<TitleIcon, Option<PathBuf>>> = RefCell::new(HashMap::new());
    static DRAWN: RefCell<Drawn> = RefCell::new(HashMap::new());
}

/// `icon` from the desktop's icon theme as `side` x `side` coverage, drawn once per size;
/// `None` when no theme has it or librsvg is missing.
pub fn coverage(icon: TitleIcon, side: u32) -> Option<std::rc::Rc<Vec<u8>>> {
    if side == 0 {
        return None;
    }
    DRAWN.with(|drawn| {
        drawn
            .borrow_mut()
            .entry((icon, side))
            .or_insert_with(|| {
                let path = FOUND.with(|found| {
                    found
                        .borrow_mut()
                        .entry(icon)
                        .or_insert_with(|| find(icon))
                        .clone()
                })?;
                RSVG.with(|rsvg| rsvg.as_ref()?.coverage(&path, side))
                    .map(std::rc::Rc::new)
            })
            .clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_the_icon_theme_gtk_is_set_to_is_read_from_its_settings() {
        let ini = "[Settings]\ngtk-theme-name=Adwaita\ngtk-icon-theme-name = Papirus\n";
        assert_eq!(setting_theme(ini).as_deref(), Some("Papirus"));
        assert_eq!(setting_theme("[Settings]\n"), None);
    }

    #[test]
    fn fr44_each_button_names_adwaitas_symbolic_icons() {
        for icon in [TitleIcon::Help, TitleIcon::Eye, TitleIcon::Pen] {
            assert!(names(icon).iter().all(|name| name.ends_with("-symbolic")));
        }
    }
}
