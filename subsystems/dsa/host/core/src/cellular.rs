//! The computer's cellular modem in a user's Android: SIM, text messages and MMS.
//!
//! Which messages cross, and when an Android has telephony at all, are the shared device
//! layer's rules ([`dsx_hal::cellular`], re-exported here). This is what is Android's own: the
//! value each boot carries ([`BOOTCONFIG_ON`]), where the user's setting and what is kept
//! between runs are, and the notification that offers a restart to a user whose SIM came later.
//!
//! An [`AndroidCellular`] is there before its user's session, because it says what a boot
//! carries before there is an Android ([`AndroidCellular::bootconfig`]). The session gives it
//! the way to its guest and to its user ([`crate::session::Session::serve_cellular`]).

use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

pub use dsx_hal::cellular::*;

use crate::android_settings::{sections, AndroidOptionsOf};
use crate::notifications::Notification;
use crate::settings::{section_text, Section, SettingsStore};
use crate::ui_language::UiLanguage;

/// What a boot's bootconfig carries when Android has telephony. Without it the image starts
/// neither the phone process nor the radio HAL, and has neither the messaging app nor the
/// telephony features.
pub const BOOTCONFIG_ON: &str = "androidboot.dsa.cellular = \"on\"\n";

/// The key of the notification that offers a restart, one of the host's own.
pub const NOTICE_KEY: &str = "dsa:cellular:restart";

/// What the session does for the modem while it is there: takes messages to the guest, and the
/// offer of a restart to the user.
pub type SessionSink = Arc<dyn Fn(ForSession) + Send + Sync>;

/// See [`SessionSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForSession {
    ToGuest(ToGuest),
    OfferRestart,
}

/// What the section keeps ([`Kept`]), which is text of its own.
#[derive(Debug, Default, Serialize, Deserialize)]
struct KeptFile {
    kept: String,
}

/// The computer's modem for one user's Android.
pub struct AndroidCellular {
    cellular: Cellular,
    session: Arc<Mutex<Option<SessionSink>>>,
    user: String,
}

impl AndroidCellular {
    /// The modem `host` finds, for `user`, whose setting and whose kept state are in `store`. A
    /// setting or a state that cannot be read is logged, and counts as the default: a message may
    /// then come twice, and none is lost.
    pub fn new(
        host: Box<dyn HostModems>,
        store: Arc<dyn SettingsStore>,
        user: &str,
    ) -> Arc<AndroidCellular> {
        let on = match store.get(user) {
            Ok(settings) => settings.android().cellular,
            Err(why) => {
                eprintln!("cellular: the settings of {user}: {why}");
                crate::android_settings::AndroidOptions::default().cellular
            }
        };
        let session = Arc::<Mutex<Option<SessionSink>>>::default();
        let kept = read_kept(&*store, user);
        let said: SaidSink = {
            let (session, user) = (Arc::clone(&session), user.to_owned());
            Arc::new(move |said| match said {
                Said::Keep(kept) => keep(&*store, &user, &kept),
                Said::Trouble(why) => eprintln!("cellular: {user}: {why}"),
                Said::ToGuest(told) => hand(&session, ForSession::ToGuest(told)),
                Said::OfferRestart => hand(&session, ForSession::OfferRestart),
            })
        };
        Arc::new(AndroidCellular {
            cellular: Cellular::new(host, on, kept, said),
            session,
            user: user.to_owned(),
        })
    }

    /// What the boot that is being made carries: [`BOOTCONFIG_ON`] when there is a SIM and the
    /// user has the feature on, and nothing otherwise. That boot is the guest from now on.
    pub fn bootconfig(&self) -> String {
        let telephony = self.cellular.starts_with_telephony();
        self.cellular.guest_started(telephony);
        if telephony {
            eprintln!(
                "cellular: {}'s Android starts with the computer's SIM",
                self.user
            );
            BOOTCONFIG_ON.to_owned()
        } else {
            String::new()
        }
    }

    /// The user's setting, as it is now.
    pub fn set_on(&self, on: bool) {
        self.cellular.set_on(on);
    }

    /// Takes a message of the guest's. Whether it was one of the radio HAL's.
    pub fn heard(&self, body: &dsa_protocol::control::envelope::Body) -> bool {
        self.cellular.heard(body)
    }

    /// Android stopped.
    pub fn guest_ended(&self) {
        self.cellular.guest_ended();
    }

    /// Hands what is for the session to `session` from now on, or to nobody.
    pub fn attach(&self, session: Option<SessionSink>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = session;
    }
}

fn hand(session: &Mutex<Option<SessionSink>>, what: ForSession) {
    let sink = session
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(sink) = sink {
        sink(what);
    }
}

fn read_kept(store: &dyn SettingsStore, user: &str) -> Kept {
    let read = store
        .section(Section::User(user, sections::CELLULAR))
        .and_then(|stored| stored.map(|it| it.parse::<KeptFile>()).transpose());
    match read {
        Ok(file) => Kept::parse(&file.unwrap_or_default().kept),
        Err(why) => {
            eprintln!("cellular: {why}");
            Kept::default()
        }
    }
}

fn keep(store: &dyn SettingsStore, user: &str, kept: &Kept) {
    let text = section_text(&KeptFile {
        kept: kept.to_text(),
    });
    if let Err(why) = store.put_section(Section::User(user, sections::CELLULAR), Some(&text)) {
        eprintln!("cellular: what {user}'s Android has of the messages is not kept: {why}");
    }
}

/// The notification that says that there is a SIM, and that Android can use it once it is
/// started again. A host shows it in the user's language ([`in_language`]).
pub fn notice() -> Notification {
    let (title, text) = words(UiLanguage::English);
    Notification {
        key: NOTICE_KEY.into(),
        app_label: crate::update::alerts::SHOWN_AS.into(),
        title: title.into(),
        text: text.into(),
        // It pops up: the user is meant to see it, but it is not urgent.
        importance: 3,
        clearable: true,
        when_millis: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_millis() as i64)
            .unwrap_or(0),
        ..Notification::default()
    }
}

/// The title and the text of [`notice`] in `lang`, if `key` is its key.
pub fn in_language(key: &str, lang: UiLanguage) -> Option<(&'static str, &'static str)> {
    (key == NOTICE_KEY).then(|| words(lang))
}

fn words(lang: UiLanguage) -> (&'static str, &'static str) {
    match lang {
        UiLanguage::English => (
            "SIM card found",
            "Restart Android to send and receive text messages with this computer's SIM.",
        ),
        UiLanguage::Korean => (
            "SIM을 찾았습니다",
            "Android를 다시 시작하면 이 컴퓨터의 SIM으로 문자를 주고받을 수 있습니다.",
        ),
        UiLanguage::Japanese => (
            "SIM カードが見つかりました",
            "Android を再起動すると、このコンピューターの SIM でメッセージを送受信できます。",
        ),
        UiLanguage::ChineseSimplified => (
            "发现 SIM 卡",
            "重启 Android 后，即可使用此电脑的 SIM 卡收发短信。",
        ),
        UiLanguage::ChineseTraditional => (
            "找到 SIM 卡",
            "重新啟動 Android 後，即可使用此電腦的 SIM 卡收發簡訊。",
        ),
        UiLanguage::Spanish => (
            "Tarjeta SIM detectada",
            "Reinicia Android para enviar y recibir mensajes de texto con la SIM de este equipo.",
        ),
        UiLanguage::French => (
            "Carte SIM détectée",
            "Redémarrez Android pour envoyer et recevoir des SMS avec la carte SIM de cet \
             ordinateur.",
        ),
        UiLanguage::German => (
            "SIM-Karte gefunden",
            "Starten Sie Android neu, um mit der SIM dieses Computers Textnachrichten zu senden \
             und zu empfangen.",
        ),
        UiLanguage::PortugueseBrazil => (
            "Chip SIM encontrado",
            "Reinicie o Android para enviar e receber mensagens de texto com o chip deste \
             computador.",
        ),
        UiLanguage::Russian => (
            "Обнаружена SIM-карта",
            "Перезапустите Android, чтобы отправлять и получать SMS с SIM-картой этого \
             компьютера.",
        ),
        UiLanguage::Italian => (
            "Scheda SIM rilevata",
            "Riavvia Android per inviare e ricevere SMS con la SIM di questo computer.",
        ),
        UiLanguage::Vietnamese => (
            "Đã tìm thấy thẻ SIM",
            "Khởi động lại Android để gửi và nhận tin nhắn bằng SIM của máy tính này.",
        ),
        UiLanguage::Indonesian => (
            "Kartu SIM ditemukan",
            "Mulai ulang Android untuk mengirim dan menerima SMS dengan SIM komputer ini.",
        ),
        UiLanguage::Turkish => (
            "SIM kart bulundu",
            "Bu bilgisayarın SIM kartıyla kısa mesaj gönderip almak için Android'i yeniden \
             başlatın.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{at_home, Asked, FakeModem};
    use super::*;
    use crate::settings::MemorySettings;

    const USER: &str = "uid:1000";

    fn store() -> Arc<MemorySettings> {
        Arc::new(MemorySettings::default())
    }

    #[test]
    fn fr62_without_a_sim_nothing_of_telephony_is_there() {
        let absent = ModemState {
            sim: Sim::Absent,
            ..ModemState::default()
        };
        for modem in [FakeModem::new(), FakeModem::with(absent)] {
            let android = AndroidCellular::new(Box::new(modem), store(), USER);
            assert_eq!(android.bootconfig(), "");
        }
        let with = AndroidCellular::new(Box::new(FakeModem::with(at_home())), store(), USER);
        assert_eq!(with.bootconfig(), "androidboot.dsa.cellular = \"on\"\n");
    }

    #[test]
    fn fr62_the_users_setting_keeps_telephony_out_of_a_boot() {
        let store = store();
        let off = store
            .get(USER)
            .unwrap()
            .with_android(|android| android.cellular = false);
        store.set(USER, &off).unwrap();
        let android = AndroidCellular::new(
            Box::new(FakeModem::with(at_home())),
            Arc::clone(&store) as Arc<dyn SettingsStore>,
            USER,
        );
        assert_eq!(android.bootconfig(), "");
        android.set_on(true);
        assert_eq!(android.bootconfig(), BOOTCONFIG_ON);
    }

    #[test]
    fn fr62_what_android_has_is_kept_for_the_next_service() {
        let store = store();
        let modem = FakeModem::with(at_home());
        let told = Arc::<Mutex<Vec<ForSession>>>::default();
        let sink = || -> SessionSink {
            let told = Arc::clone(&told);
            Arc::new(move |it| told.lock().unwrap().push(it))
        };
        let start = || {
            let android = AndroidCellular::new(
                Box::new(modem.clone()),
                Arc::clone(&store) as Arc<dyn SettingsStore>,
                USER,
            );
            android.attach(Some(sink()));
            assert_eq!(android.bootconfig(), BOOTCONFIG_ON);
            assert!(android.heard(&listening()));
            android
        };
        let received = || {
            std::mem::take(&mut *told.lock().unwrap())
                .into_iter()
                .filter_map(|it| match it {
                    ForSession::ToGuest(ToGuest::Received { id, .. }) => Some(id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let pdu = Pdu::new(vec![0x00, 0x04, 0x01, 0x02]).unwrap();
        modem.stores(1, &pdu);
        let android = start();
        let ids = received();
        assert_eq!(ids.len(), 1);
        android.heard(&dsa_protocol::control::envelope::Body::CellularAcknowledge(
            dsa_protocol::control::CellularAcknowledge {
                id: ids[0],
                has_it: true,
            },
        ));
        drop(android);

        let _again = start();
        assert_eq!(received(), [0_u32; 0]);
        // Another user of the computer has not had it.
        assert_eq!(read_kept(&*store, "uid:1001"), Kept::default());
        // A state that does not read costs no start.
        store
            .put_section(Section::User(USER, sections::CELLULAR), Some("{"))
            .unwrap();
        assert_eq!(read_kept(&*store, USER), Kept::default());
    }

    fn listening() -> dsa_protocol::control::envelope::Body {
        dsa_protocol::control::envelope::Body::CellularListening(
            dsa_protocol::control::CellularListening { listening: true },
        )
    }

    #[test]
    fn fr62_a_computer_without_a_modem_is_asked_nothing_more() {
        let modem = FakeModem::new();
        let android = AndroidCellular::new(Box::new(modem.clone()), store(), USER);
        for _ in 0..3 {
            assert_eq!(android.bootconfig(), "");
            android.guest_ended();
        }
        assert_eq!(modem.asked(), [Asked::Adapter]);
    }

    #[test]
    fn fr62_the_offer_to_restart_is_in_every_language() {
        assert!(crate::notifications::HOST_KEY_PREFIX.len() < NOTICE_KEY.len());
        assert!(NOTICE_KEY.starts_with(crate::notifications::HOST_KEY_PREFIX));
        let english = words(UiLanguage::English);
        assert_eq!(notice().title, english.0);
        for lang in UiLanguage::ALL {
            let (title, text) = in_language(NOTICE_KEY, lang).unwrap();
            assert!(
                title.contains("SIM") && text.contains("Android"),
                "{lang:?}"
            );
            for it in [title, text] {
                assert!(!it.contains(char::from_u32(0x2014).unwrap()), "{lang:?}");
            }
            assert!(lang == UiLanguage::English || text != english.1, "{lang:?}");
        }
        assert_eq!(
            in_language("0|com.example|1|null|1", UiLanguage::Korean),
            None
        );
    }
}
