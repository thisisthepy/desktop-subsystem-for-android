use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::data_backup;
use crate::host_api_conformance::FakeAndroids;
use crate::update::next_version::ReturnTo;
use crate::update::program::SetupFile;

const GIB: u64 = 1 << 30;

/// A computer that writes down what it is asked, with `free` bytes free.
struct Computer {
    free: AtomicU64,
    users: Vec<&'static str>,
    signed_out: Option<&'static str>,
    locked_out: bool,
    refuses_backup: bool,
    did: Mutex<Vec<String>>,
    status: Arc<ProgramStatus>,
    androids: Arc<FakeAndroids>,
}

impl Computer {
    fn did(&self, what: String) {
        assert!(self.androids.running().is_empty(), "{what} while it runs");
        assert!(
            self.status.installing().is_some(),
            "{what} while it may start"
        );
        self.did.lock().unwrap().push(what);
    }
}

fn header() -> Header {
    Header {
        format: data_backup::FORMAT,
        made_at: 1,
        dsa_version: "1.2.6".into(),
        image_version: None,
        parts: Vec::new(),
    }
}

impl UpdateHost for Computer {
    fn users(&self) -> Result<Vec<MovingUser>, String> {
        Ok(self
            .users
            .iter()
            .map(|user| MovingUser::new(user, PathBuf::from(user).join("android.vhdx")))
            .collect())
    }
    fn name_of(&self, user: &MovingUser) -> String {
        user.id.to_uppercase()
    }
    fn obstacle(&self, user: &MovingUser) -> Option<String> {
        (self.signed_out == Some(user.id.as_str())).then(|| format!("{} is signed out", user.id))
    }
    fn keys_ready(&self, _: &MovingUser) -> Result<(), String> {
        match self.locked_out {
            true => Err("the TPM is locked out".into()),
            false => Ok(()),
        }
    }
    fn addons_need(&self, _: &MovingUser) -> Result<Need, String> {
        Ok(Need {
            volume: "D:\\".into(),
            needed: 1,
            free: GIB,
        })
    }
    fn carry_need(&self, _: &MovingUser) -> Result<Need, String> {
        Ok(Need {
            volume: "C:\\".into(),
            needed: 4 * GIB,
            free: self.free.load(Ordering::Relaxed),
        })
    }
    fn setup_need(&self, next: &NextManifest) -> Result<Need, String> {
        Ok(Need {
            volume: "P:\\".into(),
            needed: next.setup.size + next.return_to.setup.size,
            free: GIB,
        })
    }
    fn backup_need(&self, user: &MovingUser, _: &Path) -> Result<Need, String> {
        self.carry_need(user)
    }
    fn back_up(&self, user: &MovingUser, target: &Path) -> Result<Header, String> {
        self.did(format!("back up {} to {}", user.id, target.display()));
        if self.refuses_backup {
            return Err("the drive was removed".into());
        }
        Ok(header())
    }
    fn restore(&self, user: &str, source: &Path) -> Result<Header, String> {
        self.did(format!("restore {user} from {}", source.display()));
        Ok(header())
    }
    fn move_to(
        &self,
        next: &NextManifest,
        users: Vec<MovingUser>,
        phase: &dyn Fn(ProgramPhase),
    ) -> Result<(), String> {
        phase(ProgramPhase::MovingData);
        assert_eq!(
            self.status.progress().map(|progress| progress.phase),
            Some(ProgramPhase::MovingData)
        );
        self.did(format!("move {} to {}", users.len(), next.version));
        Ok(())
    }
}

/// The computer of `users`, whose Androids run, offered 2.0, and its update.
fn computer(
    name: &str,
    users: &[&'static str],
    change: impl FnOnce(&mut Computer),
) -> (Arc<Computer>, V2Update) {
    let setup = || SetupFile {
        url: "mem://setup.exe".into(),
        size: 1,
        sha256: "ab".repeat(32),
    };
    let offer = NextManifest {
        format: 1,
        version: "2.0.0".into(),
        android_major: 17,
        setup: setup(),
        return_to: ReturnTo {
            version: "1.2.6".into(),
            setup: setup(),
        },
    };
    let state = std::env::temp_dir().join(format!("dsa-v2-update-{name}-{}", std::process::id()));
    let status = Arc::new(ProgramStatus::default());
    status.offer_next(Arc::new(NextVersion::offering(offer, "1.2.6", state)));
    let androids = Arc::new(FakeAndroids::default());
    for user in users {
        androids.android(user).unwrap().start();
    }
    let mut computer = Computer {
        free: AtomicU64::new(100 * GIB),
        users: users.to_vec(),
        signed_out: None,
        locked_out: false,
        refuses_backup: false,
        did: Mutex::default(),
        status: Arc::clone(&status),
        androids: Arc::clone(&androids),
    };
    change(&mut computer);
    let computer = Arc::new(computer);
    let update = V2Update::new(
        Arc::clone(&computer) as Arc<dyn UpdateHost>,
        androids,
        status,
    );
    (computer, update)
}

fn with_backup() -> Start {
    Start {
        backup: Some("E:/data.dsabackup".into()),
        ..Start::default()
    }
}

fn nothing_happened(computer: &Computer) {
    assert_eq!(*computer.did.lock().unwrap(), Vec::<String>::new());
    assert_eq!(computer.status.installing(), None);
    assert_eq!(computer.status.progress(), None);
}

#[test]
fn fr56_going_on_without_a_backup_takes_the_users_word() {
    let (computer, update) = computer("word", &["ann"], |_| {});
    let why = update.start("ann", &Start::default()).unwrap_err();
    assert!(why.contains("without a backup"), "{why}");
    nothing_happened(&computer);
    assert_eq!(computer.androids.running().len(), 1, "Android goes on");
    update
        .start(
            "ann",
            &Start {
                without_backup: true,
                ..Start::default()
            },
        )
        .unwrap();
    assert_eq!(*computer.did.lock().unwrap(), ["move 1 to 2.0.0"]);
}

#[test]
fn fr56_keys_that_cannot_be_sealed_for_2_0_start_nothing() {
    let (computer, update) = computer("locked", &["ann"], |computer| computer.locked_out = true);
    let why = update.start("ann", &with_backup()).unwrap_err();
    assert_eq!(why, "the TPM is locked out");
    nothing_happened(&computer);
    assert_eq!(computer.androids.running().len(), 1, "Android goes on");
}

#[test]
fn fr56_the_backup_is_made_before_the_data_moves_and_android_stays_stopped() {
    let (computer, update) = computer("order", &["ann"], |_| {});
    let started = update.start("ann", &with_backup()).unwrap();
    assert_eq!(started.installing.as_deref(), Some("2.0.0"));
    assert_eq!(
        *computer.did.lock().unwrap(),
        ["back up ann to E:/data.dsabackup", "move 1 to 2.0.0"]
    );
    // Until 2.0 is there: an Android that started now would write data nobody carries.
    assert_eq!(computer.status.installing().as_deref(), Some("2.0.0"));
    assert!(update.start("ann", &with_backup()).is_err());
    assert!(update.back_up("ann", Path::new("again")).is_err());
}

#[test]
fn fr56_a_backup_that_fails_ends_the_update_with_nothing_changed() {
    let (computer, update) = computer("fails", &["ann"], |computer| computer.refuses_backup = true);
    let why = update.start("ann", &with_backup()).unwrap_err();
    assert_eq!(why, "the drive was removed");
    assert_eq!(computer.did.lock().unwrap().len(), 1);
    assert_eq!(computer.status.installing(), None);
    assert_eq!(computer.status.progress(), None);
}

#[test]
fn fr56_too_little_room_starts_nothing_and_says_how_much_is_missing() {
    // Room for the data but not for the data and its backup on the same volume.
    let (computer, update) = computer("room", &["ann"], |computer| {
        computer.free = AtomicU64::new(7 * GIB)
    });
    let why = update.start("ann", &with_backup()).unwrap_err();
    assert!(why.contains("C:\\ needs 1024 MiB more"), "{why}");
    nothing_happened(&computer);
    // The page says it before the user starts.
    computer.free.store(3 * GIB, Ordering::Relaxed);
    let state = update.state("ann");
    assert_eq!(state.version.as_deref(), Some("2.0.0"));
    assert!(state.obstacle.unwrap().contains("1024 MiB more"));
}

#[test]
fn fr56_other_accounts_move_only_when_the_user_was_told() {
    let (computer, update) = computer("others", &["ann", "bob"], |_| {});
    assert_eq!(update.state("ann").others, ["BOB"]);
    let why = update.start("ann", &with_backup()).unwrap_err();
    assert!(why.contains("BOB"), "{why}");
    nothing_happened(&computer);
    let start = Start {
        other_accounts: true,
        ..with_backup()
    };
    update.start("ann", &start).unwrap();
    assert_eq!(
        computer.did.lock().unwrap().last().unwrap(),
        "move 2 to 2.0.0"
    );
}

#[test]
fn fr56_an_account_whose_data_cannot_move_now_starts_nothing() {
    let (computer, update) = computer("signed-out", &["ann", "bob"], |computer| {
        computer.signed_out = Some("bob")
    });
    assert_eq!(
        update.state("ann").obstacle.as_deref(),
        Some("bob is signed out")
    );
    let start = Start {
        other_accounts: true,
        ..with_backup()
    };
    assert_eq!(
        update.start("ann", &start).unwrap_err(),
        "bob is signed out"
    );
    nothing_happened(&computer);
}

#[test]
fn fr56_a_backup_and_a_restore_stop_android_and_let_it_start_again() {
    let (computer, update) = computer("alone", &["ann", "bob"], |_| {});
    // Only the user's own Android stops.
    computer.androids.of("bob").unwrap().stop();
    update.back_up("ann", Path::new("file")).unwrap();
    assert_eq!(computer.androids.running().len(), 1, "it ran before");
    update.restore("ann", Path::new("file")).unwrap();
    assert_eq!(
        *computer.did.lock().unwrap(),
        ["back up ann to file", "restore ann from file"]
    );
    assert_eq!(computer.status.installing(), None);
    assert_eq!(computer.status.held_because(), None);
}

#[test]
fn fr55_the_answers_are_kept_and_the_update_stays_offered() {
    let (_, update) = computer("answers", &["ann"], |_| {});
    assert_eq!(update.state("ann").answer, None);
    update.answer("ann", Answer::Stay).unwrap();
    let state = update.state("ann");
    assert_eq!(state.answer, Some(Answer::Stay));
    assert_eq!(state.version.as_deref(), Some("2.0.0"));
}

/// Connects as `ann`.
struct AsAnn(dsa_transport::local::MemoryLocalConnector);

impl dsa_transport::Connector for AsAnn {
    fn connect(
        &mut self,
        _: Duration,
    ) -> Result<Box<dyn dsa_transport::Connection>, dsa_transport::TransportError> {
        self.0.connect_as(dsa_transport::local::Peer {
            user: "ann".into(),
            administrator: false,
        })
    }
}

#[test]
fn fr55_the_local_api_offers_answers_and_starts_the_next_version() {
    use crate::host_api::{ClientError, HostApiClient, HostApiService};
    let (computer, update) = computer("api", &["ann", "bob"], |_| {});
    let (listener, connector) = dsa_transport::local::pair();
    let service = HostApiService::new(computer.androids.clone(), "test service")
        .with_v2_update(Arc::new(update));
    let _service =
        crate::host_api_conformance::RunningService::start_service(Box::new(listener), service);
    let mut client =
        HostApiClient::connect(&mut AsAnn(connector), "a", Duration::from_secs(10)).unwrap();

    let state = client.next_version().unwrap();
    assert_eq!(state.version.as_deref(), Some("2.0.0"));
    assert_eq!(state.answer, None);
    assert_eq!(state.others, ["BOB"]);
    assert_eq!(state.obstacle, None);
    assert!(state
        .needs
        .iter()
        .any(|need| need.volume == "C:\\" && need.needed == 8 * GIB));
    client.answer_next_version(Answer::Stay).unwrap();
    assert_eq!(client.next_version().unwrap().answer, Some(Answer::Stay));

    // The service says what is missing, and nothing begins.
    let refused = client.start_next_version(&Start {
        without_backup: true,
        ..Start::default()
    });
    match refused {
        Err(ClientError::Service { detail, .. }) => assert!(detail.contains("BOB"), "{detail}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    let relative = client.back_up_data(Path::new("data.dsabackup"));
    assert!(
        matches!(&relative, Err(ClientError::Service { detail, .. }) if detail.contains("full path")),
        "{relative:?}"
    );
    nothing_happened(&computer);

    let update = client
        .start_next_version(&Start {
            backup: None,
            without_backup: true,
            other_accounts: true,
        })
        .unwrap();
    assert_eq!(update.installing.as_deref(), Some("2.0.0"));
    assert_eq!(*computer.did.lock().unwrap(), ["move 2 to 2.0.0"]);
}
