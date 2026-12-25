//! DSA's own icon in the desktop's panel, as a StatusNotifierItem (`org.kde.StatusNotifierItem`)
//! with its menu over `com.canonical.dbusmenu`, which KDE Plasma, the GNOME AppIndicator
//! extension, Cinnamon, Xfce and the other panels that show tray icons read.
//!
//! The icon, its tooltip and its menu say what [`dsa_host_core::stack_tray`] decides; this
//! module only puts them on the session bus. The panel asks for the menu's layout when it
//! opens the menu, so the items' enabled state is worked out then, and a change of state tells
//! the panel with a signal.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use zbus::blocking::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use dsa_host_core::stack_tray::{TrayBadge, TrayMenuItem};

/// The item's tooltip as the status notifier interface carries it: an icon name, pixmaps (width,
/// height, bytes), a title and a text.
type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);
/// One item of the menu as the menu interface carries it: its ID, its properties and its
/// children.
type MenuLayout = (i32, HashMap<String, Value<'static>>, Vec<Value<'static>>);

/// The item's object path, which panels look for by default.
pub const ITEM_PATH: &str = "/StatusNotifierItem";
/// The menu's object path.
pub const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// DSA's symbolic icon in the hicolor theme, which the packages install.
pub const ICON_NAME: &str = "io.github.thisisthepy.DSA-symbolic";

/// The panel indicator's own icons, one for each state badge: DSA's window in the manner of
/// Adwaita's symbolic status icons, the badge a symbolic emblem at the bottom right. They are
/// in `hicolor/scalable/status`, and the panel recolours them to match its other indicators.
pub fn tray_icon_name(badge: TrayBadge) -> &'static str {
    match badge {
        TrayBadge::None => "io.github.thisisthepy.DSA.Tray-symbolic",
        TrayBadge::Stopped => "io.github.thisisthepy.DSA.Tray-stopped-symbolic",
        TrayBadge::Attention => "io.github.thisisthepy.DSA.Tray-attention-symbolic",
    }
}

/// Where the packages install the icon for `badge`, under the data folder (`/usr/share`).
pub fn tray_icon_path(badge: TrayBadge) -> String {
    format!(
        "icons/hicolor/scalable/status/{}.svg",
        tray_icon_name(badge)
    )
}

/// What the user did with the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemEvent {
    /// A menu item with this ID was clicked.
    Chosen(u32),
    /// What the item shows changed: the program sends this to its own loop.
    Changed,
    /// The program is ending: the program sends this to its own loop.
    Quit,
}

/// What the item and its menu show now. The host keeps it current through [`StatusItem`].
pub trait ItemFacts: Send + Sync + 'static {
    fn tooltip(&self) -> String;
    fn menu(&self) -> Vec<TrayMenuItem>;
    /// The state badge the icon carries now.
    fn badge(&self) -> TrayBadge;
}

struct Item {
    facts: std::sync::Arc<dyn ItemFacts>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    /// A left click: the menu is all the item has, so it is offered as the menu.
    fn activate(&self, _x: i32, _y: i32) {}

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "SystemServices"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "dsa"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        dsa_host_core::ui_text::stack_tray::PRODUCT
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        tray_icon_name(self.facts.badge())
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    /// The icon name, no pixmaps, the title and the state.
    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        let tooltip = self.facts.tooltip();
        let (title, text) = tooltip.split_once('\n').unwrap_or((tooltip.as_str(), ""));
        (
            tray_icon_name(self.facts.badge()).to_string(),
            Vec::new(),
            title.to_string(),
            text.to_string(),
        )
    }

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    facts: std::sync::Arc<dyn ItemFacts>,
    events: Sender<ItemEvent>,
    revision: u32,
}

/// The properties of a menu item, as dbusmenu names them.
fn item_properties(item: &TrayMenuItem) -> HashMap<String, Value<'static>> {
    let mut properties = HashMap::new();
    properties.insert("label".to_string(), Value::from(item.label.to_string()));
    properties.insert("enabled".to_string(), Value::from(item.enabled));
    if let Some(checked) = item.checked {
        properties.insert(
            "toggle-type".to_string(),
            Value::from("checkmark".to_string()),
        );
        properties.insert("toggle-state".to_string(), Value::from(i32::from(checked)));
    }
    properties
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    /// The menu: the root (ID 0) and its items, with each item's state as it is now.
    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, MenuLayout) {
        let children: Vec<Value<'static>> = self
            .facts
            .menu()
            .iter()
            .map(|item| {
                let child: (i32, HashMap<String, Value<'static>>, Vec<Value<'static>>) =
                    (item.id as i32, item_properties(item), Vec::new());
                Value::from(child)
            })
            .collect();
        let mut root = HashMap::new();
        root.insert(
            "children-display".to_string(),
            Value::from("submenu".to_string()),
        );
        (self.revision, (0, root, children))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, Value<'static>>)> {
        self.facts
            .menu()
            .iter()
            .filter(|item| ids.is_empty() || ids.contains(&(item.id as i32)))
            .map(|item| (item.id as i32, item_properties(item)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<Value<'static>> {
        self.facts
            .menu()
            .iter()
            .find(|item| item.id as i32 == id)
            .and_then(|item| item_properties(item).remove(&name))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no property {name} of {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        self.chose(id, &event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in &events {
            self.chose(*id, event_id);
        }
        Vec::new()
    }

    /// The layout is made when it is asked for, so it never needs updating before it shows.
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    #[zbus(out_args("updates_needed", "id_errors"))]
    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

impl Menu {
    fn chose(&self, id: i32, event_id: &str) {
        let enabled = self
            .facts
            .menu()
            .iter()
            .any(|item| item.id as i32 == id && item.enabled);
        if event_id == "clicked" && enabled {
            let _ = self.events.send(ItemEvent::Chosen(id as u32));
        }
    }
}

/// DSA's item on the session bus.
pub struct StatusItem {
    connection: Connection,
    /// The badge the panel was last told about.
    shown_badge: std::sync::Mutex<TrayBadge>,
}

impl StatusItem {
    /// Serves the item and its menu, and registers it with the panel's watcher when there is
    /// one (and again whenever a watcher appears). Clicks go to `events`.
    pub fn open(
        facts: std::sync::Arc<dyn ItemFacts>,
        events: Sender<ItemEvent>,
    ) -> Result<StatusItem, String> {
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let shown_badge = std::sync::Mutex::new(facts.badge());
        let connection = zbus::blocking::connection::Builder::session()
            .and_then(|builder| builder.name(name.as_str()))
            .and_then(|builder| {
                builder.serve_at(
                    ITEM_PATH,
                    Item {
                        facts: facts.clone(),
                    },
                )
            })
            .and_then(|builder| {
                builder.serve_at(
                    MENU_PATH,
                    Menu {
                        facts,
                        events,
                        revision: 1,
                    },
                )
            })
            .and_then(|builder| builder.build())
            .map_err(|e| format!("cannot serve the panel icon on the session bus: {e}"))?;
        let item = StatusItem {
            connection,
            shown_badge,
        };
        // The watcher may come later (a panel that starts after this program), or restart;
        // each time it appears the item registers again. The registration now covers a
        // watcher that is already there.
        let _ = item.register(&name);
        let watching = item.connection.clone();
        std::thread::Builder::new()
            .name("dsa-tray-watcher".into())
            .spawn(move || {
                let Ok(bus) = zbus::blocking::fdo::DBusProxy::new(&watching) else {
                    return;
                };
                let Ok(changes) = bus.receive_name_owner_changed_with_args(&[(0, WATCHER)]) else {
                    return;
                };
                for change in changes {
                    let appeared = change
                        .args()
                        .is_ok_and(|args| args.new_owner().as_ref().is_some());
                    if appeared {
                        let _ = register_with(&watching, &name);
                    }
                }
            })
            .map_err(|e| format!("cannot watch for the panel: {e}"))?;
        Ok(item)
    }

    fn register(&self, name: &str) -> Result<(), String> {
        register_with(&self.connection, name)
    }

    /// Tells the panel the icon, the tooltip and the menu changed. The panel asks for the icon
    /// name again only after `NewIcon`, which is sent only when the badge changed.
    pub fn changed(&self) {
        let server = self.connection.object_server();
        if let Ok(item) = server.interface::<_, Item>(ITEM_PATH) {
            let badge = item.get().facts.badge();
            let mut shown = self.shown_badge.lock().unwrap_or_else(|e| e.into_inner());
            if std::mem::replace(&mut *shown, badge) != badge {
                let _ = zbus::block_on(Item::new_icon(item.signal_emitter()));
            }
            let _ = zbus::block_on(Item::new_tool_tip(item.signal_emitter()));
        }
        if let Ok(menu) = server.interface::<_, Menu>(MENU_PATH) {
            let revision = {
                let mut menu = menu.get_mut();
                menu.revision = menu.revision.wrapping_add(1);
                menu.revision
            };
            let _ = zbus::block_on(Menu::layout_updated(menu.signal_emitter(), revision, 0));
        }
    }
}

fn register_with(connection: &Connection, name: &str) -> Result<(), String> {
    connection
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some(WATCHER),
            "RegisterStatusNotifierItem",
            &(name,),
        )
        .map(drop)
        .map_err(|e| format!("the panel did not take DSA's icon: {e}"))
}
