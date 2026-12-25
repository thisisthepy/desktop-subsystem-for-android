use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ed25519_dalek::{Signer, SigningKey};

use super::*;
use crate::update::to_hex;

const LIST: &str = "mem://next.json";
const DAY: u64 = 24 * 60 * 60;

#[derive(Default)]
struct Served(HashMap<String, Vec<u8>>);

impl Fetch for Served {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        let bytes = self.0.get(url).ok_or_else(|| format!("{url}: HTTP 404"))?;
        out.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[5; 32])
}

fn setup(version: &str) -> SetupFile {
    SetupFile {
        url: format!("mem://setup-{version}.exe"),
        size: 5,
        sha256: "ab".repeat(32),
    }
}

fn list(version: &str, back: &str) -> NextManifest {
    NextManifest {
        format: FORMAT,
        version: version.into(),
        android_major: 17,
        setup: setup(version),
        return_to: ReturnTo {
            version: back.into(),
            setup: setup(back),
        },
    }
}

fn serve(list: &NextManifest, signer: &SigningKey) -> Served {
    let bytes = serde_json::to_vec(list).unwrap();
    let signature = to_hex(&signer.sign(&bytes).to_bytes()).into_bytes();
    Served(HashMap::from([
        (LIST.to_string(), bytes),
        (format!("{LIST}.sig"), signature),
    ]))
}

struct Computer {
    dir: PathBuf,
    time: Arc<AtomicU64>,
}

impl Computer {
    fn new(name: &str) -> Computer {
        let dir = std::env::temp_dir().join(format!("dsa-next-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Computer {
            dir,
            time: Arc::new(AtomicU64::new(1_000 * DAY)),
        }
    }

    /// The service as it starts: only what is on the disk is known.
    fn service(&self) -> NextVersion {
        let time = Arc::clone(&self.time);
        NextVersion::open(
            NextVersionSettings {
                list_url: LIST.into(),
                keys: vec![key().verifying_key()],
                running: "1.2.6".into(),
                state: self.dir.join("next-version.json"),
            },
            Box::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap()
    }

    fn days(&self, days: u64) {
        self.time.fetch_add(days * DAY, Ordering::Relaxed);
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn fr55_nobody_is_told_until_a_signed_list_offers_the_next_version() {
    let computer = Computer::new("until");
    let next = computer.service();
    assert!(next.untold("ann").is_none());
    // No list is published yet.
    assert!(next.check(&Served::default()).is_err());
    assert!(next.untold("ann").is_none());
    // A list somebody else signed.
    let forged = serve(&list("2.0.0", "1.2.6"), &SigningKey::from_bytes(&[6; 32]));
    assert!(matches!(
        next.check(&forged),
        Err(ProgramError::BadSignature(_))
    ));
    assert!(next.untold("ann").is_none());
    assert!(next.offer().is_none());

    next.check(&serve(&list("2.0.0", "1.2.6"), &key())).unwrap();
    let alert = next.untold("ann").unwrap();
    assert_eq!(alert.key(), "dsa:update:next:offered:2.0.0");
}

#[test]
fn fr55_a_user_is_told_once_and_asked_again_as_they_answered() {
    let computer = Computer::new("answers");
    let next = computer.service();
    let served = serve(&list("2.0.0", "1.2.6"), &key());
    next.check(&served).unwrap();
    for user in ["ann", "bob", "cho"] {
        let alert = next.untold(user).unwrap();
        next.told(user, &alert).unwrap();
        assert!(next.untold(user).is_none(), "{user} is told once");
    }
    computer.days(1);
    next.answer("ann", Answer::Later).unwrap();
    next.answer("bob", Answer::Stay).unwrap();
    // cho closed the notification without an answer.

    // A restart of the service asks nobody again, and neither does another check.
    let next = computer.service();
    next.check(&served).unwrap();
    for user in ["ann", "bob", "cho"] {
        assert!(next.untold(user).is_none(), "{user}");
    }
    assert_eq!(next.answer_of("ann"), Some(Answer::Later));
    assert_eq!(next.answer_of("bob"), Some(Answer::Stay));
    assert_eq!(next.answer_of("cho"), None);

    computer.days(6);
    assert!(
        next.untold("cho").is_some(),
        "7 days after the notification"
    );
    assert!(next.untold("ann").is_none(), "6 days after the answer");
    computer.days(1);
    assert!(next.untold("ann").is_some(), "7 days after the answer");

    // Staying is for good, whatever version comes next, and the offer stays in the settings.
    computer.days(1000);
    next.check(&serve(&list("2.1.0", "1.2.6"), &key())).unwrap();
    assert!(next.untold("bob").is_none());
    assert_eq!(next.offer().unwrap().version, "2.1.0");
    // They may still change their mind in the settings.
    next.answer("bob", Answer::Later).unwrap();
    computer.days(7);
    assert!(next.untold("bob").is_some());
}

#[test]
fn fr55_a_clock_set_back_does_not_ask_at_once() {
    let computer = Computer::new("clock");
    let next = computer.service();
    next.check(&serve(&list("2.0.0", "1.2.6"), &key())).unwrap();
    next.answer("ann", Answer::Later).unwrap();
    computer.time.store(DAY, Ordering::Relaxed);
    assert!(next.untold("ann").is_none());
}

#[test]
fn fr55_a_check_wakes_the_desktops_that_wait() {
    let computer = Computer::new("wake");
    let next = computer.service();
    let bell = crate::queue::Bell::new();
    next.ring_on(&bell);
    next.check(&serve(&list("2.0.0", "1.2.6"), &key())).unwrap();
    let mut heard = 0;
    bell.wait_until(&mut heard, Some(std::time::Instant::now()));
    assert_ne!(heard, 0, "the check rang");
}

#[test]
fn fr56_a_version_to_go_back_to_is_never_older_than_the_one_running() {
    assert!(offered_to("1.2.6", &list("2.0.0", "1.2.6")).is_ok());
    assert!(offered_to("1.2.6", &list("2.0.0", "1.3.0")).is_ok());
    let why = offered_to("1.2.6", &list("2.0.0", "1.2.5")).unwrap_err();
    assert!(why.contains("1.2.5"), "{why}");
    assert!(offered_to("1.2.6", &list("2.0.0", "2.0.0")).is_err());
    // Not a later major version: an ordinary update, which the ordinary lists carry.
    assert!(offered_to("1.2.6", &list("1.3.0", "1.2.6")).is_err());
}

#[test]
fn fr55_a_list_that_names_no_way_back_is_refused() {
    let mut value = serde_json::to_value(list("2.0.0", "1.2.6")).unwrap();
    value.as_object_mut().unwrap().remove("return_to");
    let bytes = serde_json::to_vec(&value).unwrap();
    let signature = to_hex(&key().sign(&bytes).to_bytes());
    assert!(matches!(
        verify(&bytes, &signature, &[key().verifying_key()]),
        Err(ProgramError::BadList(_))
    ));
}
