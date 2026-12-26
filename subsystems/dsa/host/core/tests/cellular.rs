//! The computer's modem as a user's session lends it to Android: what each boot carries, the
//! messages between the modem and the guest's radio HAL, the user's setting, and the offer to
//! restart for a SIM that comes later. The modem is one the test plays, and everything runs over
//! the in-memory transport.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::android_api::conformance::Waited;
use dsa_host_core::cellular::fake::{at_home, Asked, FakeModem};
use dsa_host_core::cellular::{
    AndroidCellular, ModemState, Pdu, SendFailure, Sim, BOOTCONFIG_ON, NOTICE_KEY,
};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::notifications::NotificationEvent;
use dsa_host_core::session::{Session, SessionConfig, SessionState};
use dsa_host_core::settings::MemorySettings;
use dsa_host_core::test_guest::TestGuest;
use dsa_protocol::auth::BootSecret;
use dsa_protocol::control::{self, envelope::Body, Envelope, Role};
use dsa_protocol::encode;
use dsa_protocol::handshake::{guest_connect, local_hello};
use dsa_transport::memory::{self, MemoryConnector};
use dsa_transport::{Connection, Connector};

const WAIT: Duration = Duration::from_secs(10);

/// A guest that asks for its boot's bootconfig as a launcher does, and keeps it and the secret.
#[derive(Clone)]
struct Launcher {
    cellular: Arc<AndroidCellular>,
    boot: Arc<Waited<Option<(BootSecret, String)>>>,
}

impl TestGuest for Launcher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        let bootconfig = self.cellular.bootconfig();
        self.boot.set(Some((secret.clone(), bootconfig)));
        Ok(())
    }
    fn stop(&mut self, _timeout: Duration) -> Result<(), String> {
        self.boot.set(None);
        Ok(())
    }
}

struct Computer {
    session: Session,
    launcher: Launcher,
    connector: MemoryConnector,
}

impl Computer {
    fn with(modem: &FakeModem) -> Computer {
        let cellular = AndroidCellular::new(
            Box::new(modem.clone()),
            Arc::new(MemorySettings::default()),
            "uid:1000",
        );
        let launcher = Launcher {
            cellular: Arc::clone(&cellular),
            boot: Arc::default(),
        };
        let (listener, connector) = memory::pair();
        let session = Session::new(
            launcher.clone(),
            Box::new(listener),
            ControlHandshake::new("dsa-host test", WAIT),
            SessionConfig {
                connect_timeout: WAIT,
                stop_timeout: WAIT,
                ..SessionConfig::default()
            },
        );
        session.serve_cellular(cellular);
        Computer {
            session,
            launcher,
            connector,
        }
    }

    /// Starts Android. What its boot carries, and its end of the channel.
    fn start(&mut self) -> (String, Box<dyn Connection>) {
        self.session.start();
        let (secret, bootconfig) = self
            .launcher
            .boot
            .wait_for(WAIT, |boot| boot.clone())
            .expect("the guest never started");
        let mut guest = self.connector.connect(WAIT).expect("the guest connects");
        guest_connect(
            guest.as_mut(),
            &local_hello(Role::Guest, "dsa-guestd test"),
            &secret,
            WAIT,
        )
        .expect("the host accepts the guest");
        say(
            &mut guest,
            Body::GuestBoot(control::GuestBoot {
                boot_completed: true,
                agent_connected: true,
            }),
        );
        assert!(self.session.wait_for(SessionState::Active, WAIT));
        (bootconfig, guest)
    }

    fn stop(&self) {
        self.session.stop();
        assert!(self.session.wait_for(SessionState::Stopped, WAIT));
    }
}

fn say(guest: &mut Box<dyn Connection>, body: Body) {
    guest
        .send(&encode(&Envelope { body: Some(body) }))
        .expect("the guest sends");
}

fn listen(guest: &mut Box<dyn Connection>) {
    say(
        guest,
        Body::CellularListening(control::CellularListening { listening: true }),
    );
}

/// The next message of the modem's to the guest, past any other.
fn hears(guest: &mut Box<dyn Connection>) -> Body {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "the guest was never told");
        let frame = guest.recv(Some(WAIT)).expect("a message for the guest");
        let body = dsa_protocol::decode(&frame).expect("well formed").body;
        if let Some(body) = body.filter(dsa_host_core::cellular::is_host_message) {
            return body;
        }
    }
}

fn received(guest: &mut Box<dyn Connection>) -> control::CellularReceived {
    match hears(guest) {
        Body::CellularReceived(received) => received,
        other => panic!("not a message that arrived: {other:?}"),
    }
}

fn answer(guest: &mut Box<dyn Connection>, id: u32) {
    say(
        guest,
        Body::CellularAcknowledge(control::CellularAcknowledge { id, has_it: true }),
    );
}

fn deliver(last: u8) -> Pdu {
    Pdu::new(vec![0x00, 0x04, 0x01, last]).unwrap()
}

fn submit(last: u8) -> Pdu {
    Pdu::new(vec![0x00, 0x01, 0x00, last]).unwrap()
}

fn send(guest: &mut Box<dyn Connection>, id: u32, pdu: &Pdu) {
    say(
        guest,
        Body::CellularSend(control::CellularSend {
            id,
            pdu: pdu.bytes().to_vec(),
        }),
    );
}

/// The messages the modem was asked to send since the last time. What it keeps is read beside that, as soon
/// as the guest listens.
fn sent_by(modem: &FakeModem) -> Vec<Asked> {
    let mut asked = modem.asked();
    asked.retain(|asked| matches!(asked, Asked::Send(_)));
    asked
}

fn without_sim() -> ModemState {
    ModemState {
        sim: Sim::Absent,
        ..ModemState::default()
    }
}

#[test]
fn fr62_a_received_sms_arrives_once() {
    let modem = FakeModem::with(at_home());
    modem.stores(1, &deliver(1));
    let mut computer = Computer::with(&modem);
    let (bootconfig, mut guest) = computer.start();
    assert_eq!(bootconfig, BOOTCONFIG_ON);

    listen(&mut guest);
    assert!(matches!(hears(&mut guest), Body::HostCellular(_)));
    let first = received(&mut guest);
    assert_eq!(first.pdu, deliver(1).bytes());
    answer(&mut guest, first.id);
    modem.arrives(2, &deliver(2));
    let second = received(&mut guest);
    assert_eq!(second.pdu, deliver(2).bytes());

    // Android stops before it said it has the second. The next one is handed that alone.
    computer.stop();
    drop(guest);
    let (_, mut guest) = computer.start();
    listen(&mut guest);
    assert!(matches!(hears(&mut guest), Body::HostCellular(_)));
    let again = received(&mut guest);
    assert_eq!(again.pdu, deliver(2).bytes());
    answer(&mut guest, again.id);
    modem.arrives(3, &deliver(3));
    assert_eq!(received(&mut guest).pdu, deliver(3).bytes());
}

#[test]
fn fr62_a_message_is_sent_once_and_its_end_comes_back() {
    let modem = FakeModem::with(at_home());
    let mut computer = Computer::with(&modem);
    let (_, mut guest) = computer.start();
    listen(&mut guest);
    assert!(matches!(hears(&mut guest), Body::HostCellular(_)));

    modem.next_ends(Err(SendFailure::Failed(Some(38))));
    send(&mut guest, 5, &submit(1));
    let Body::CellularSent(sent) = hears(&mut guest) else {
        panic!("no end of the message");
    };
    assert_eq!(sent.id, 5);
    assert_eq!(sent.outcome(), control::CellularOutcome::Failed);
    assert_eq!(sent_by(&modem), [Asked::Send(submit(1))]);

    // The user turns the feature off: the SIM goes, and nothing is sent any more.
    computer.session.set_cellular(false);
    let Body::HostCellular(state) = hears(&mut guest) else {
        panic!("no word of the SIM");
    };
    assert_eq!(state.sim(), control::CellularSim::Absent);
    send(&mut guest, 6, &submit(2));
    let Body::CellularSent(sent) = hears(&mut guest) else {
        panic!("no end of the message");
    };
    assert_eq!(sent.outcome(), control::CellularOutcome::Refused);
    assert_eq!(modem.asked(), []);
    computer.stop();
    assert_eq!(computer.start().0, "");
}

#[test]
fn fr62_a_sim_inserted_later_is_offered() {
    let modem = FakeModem::with(without_sim());
    let mut computer = Computer::with(&modem);
    let (bootconfig, _guest) = computer.start();
    assert_eq!(bootconfig, "");

    // No program of the user's shows notifications yet: the first that does is told.
    modem.set_state(at_home());
    modem.set_state(without_sim());
    modem.set_state(at_home());
    let shown = computer.session.watch_notifications();
    let Ok(NotificationEvent::Posted(offer)) = shown.recv_timeout(WAIT) else {
        panic!("no offer");
    };
    assert_eq!(offer.key, NOTICE_KEY);
    let later = computer.session.watch_notifications();
    assert!(later.try_recv().is_err(), "offered twice");
    assert_eq!(computer.session.state(), SessionState::Active);

    // Android is started again, and has the SIM. The offer is taken back.
    computer.stop();
    assert_eq!(
        shown.recv_timeout(WAIT),
        Ok(NotificationEvent::Removed {
            key: NOTICE_KEY.into()
        })
    );
    assert_eq!(computer.start().0, BOOTCONFIG_ON);
    assert!(shown.try_recv().is_err(), "offered once more");
}

#[test]
fn fr62_a_guest_without_a_sim_is_told_nothing_of_the_modem() {
    let modem = FakeModem::new();
    let mut computer = Computer::with(&modem);
    let (bootconfig, mut guest) = computer.start();
    assert_eq!(bootconfig, "");
    // Whatever says it is the radio HAL there: the next thing the guest hears is of something else.
    listen(&mut guest);
    send(&mut guest, 1, &submit(1));
    let stopped = Instant::now() + WAIT;
    computer.session.stop();
    while let Ok(frame) = guest.recv(Some(WAIT)) {
        assert!(Instant::now() < stopped, "the guest was never stopped");
        let body = dsa_protocol::decode(&frame).expect("well formed").body;
        assert!(!body
            .as_ref()
            .is_some_and(dsa_host_core::cellular::is_host_message));
    }
    assert_eq!(modem.asked(), [Asked::Adapter]);
}
