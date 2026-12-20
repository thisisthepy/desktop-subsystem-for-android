//! The local API over a real named pipe.
#![cfg(windows)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dsa_host_windows::pipe::{
    NamedPipeConnector, NamedPipeListener, PipeStarts, DEFAULT_PIPE_SDDL,
};
use dsa_transport::local::{LocalListener, PeerIgnoringListener};
use dsa_transport::{Connector, Listener};

/// Grants the current user too, since CI runs tests in a service session, not
/// interactively, and IU would not match.
const TEST_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;OW)(A;;GRGW;;;AU)";

fn fresh_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "dsa-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn pipe_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
    let name = fresh_name();
    let listener = NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe");
    (
        Box::new(PeerIgnoringListener(listener)),
        Box::new(NamedPipeConnector { name }),
    )
}

dsa_transport::transport_conformance!(pipe_pair());

fn pipe_local_pair() -> dsa_host_core::android_api::conformance::LocalPair {
    let name = fresh_name();
    let listener = NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe");
    (
        Box::new(listener),
        Box::new(NamedPipeConnector { name }),
        dsa_host_windows::pipe::current_user_sid().unwrap(),
    )
}

/// The local API itself over a real named pipe.
mod host_api {
    use super::*;
    dsa_host_core::host_api_conformance!(pipe_local_pair());
    dsa_host_core::android_api_conformance!(pipe_local_pair());
}

/// Where the guest's kernel is a program of this host, its connections come over a pipe.
mod link {
    use super::*;
    use dsa_host_windows::pipe::{
        current_user_sid, given_stream, Inside, LinkForm, LinkListener, PassingListener,
    };

    fn link_pair() -> (Box<dyn Listener>, Box<dyn Connector>) {
        let name = fresh_name();
        let user = current_user_sid().unwrap();
        let listener = LinkListener::bind(&name, &user, None, LinkForm::Messages).unwrap();
        (Box::new(listener), Box::new(NamedPipeConnector { name }))
    }

    dsa_transport::transport_conformance!(link_pair());

    /// A program that listens for the guest again tells the kernel's process so, which wakes the
    /// guest: the kernel here is this process, which does not run in a container.
    #[test]
    fn nfr5_a_link_listener_tells_the_kernel_that_it_listens_again() {
        use dsx_kernel::links::{Keeper, Links, Program};
        let name = fresh_name();
        let (raise, raised) = std::sync::mpsc::channel();
        let raise = std::sync::Mutex::new(raise);
        let program = Program {
            name: "graphics".to_owned(),
            place: dsa_host_windows::pipe::pipe_path(&name),
            keeper: Keeper::User,
            memory: None,
        };
        let links = Links::new(&[program], move || {
            let _ = raise.lock().unwrap().send(());
        });
        // The presence word: how often the program went away above bit 0, and in bit 0 whether
        // it is there.
        let presence = |gone: u64, here: bool| gone << 1 | u64::from(here);
        assert_eq!(links.presence(0), presence(0, true));
        let user = current_user_sid().unwrap();
        let _listener = LinkListener::bind(&name, &user, None, LinkForm::Bytes).unwrap();
        raised
            .recv_timeout(Duration::from_secs(10))
            .expect("the kernel was not told");
        assert_eq!(links.presence_news() & 1, 1);
        // It had the program as there, so the one it had went away and this one came.
        assert_eq!(links.presence(0), presence(1, true));
    }

    #[test]
    fn pr1_bytes_come_as_the_guest_wrote_them() {
        use std::io::Write;
        let name = fresh_name();
        let user = current_user_sid().unwrap();
        let mut listener = LinkListener::bind(&name, &user, None, LinkForm::Bytes).unwrap();
        let mut guest = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\{name}"))
            .unwrap();
        guest.write_all(b"stream").unwrap();
        let mut host = listener.accept(Some(Duration::from_secs(10))).unwrap();
        let mut bytes = [0; 16];
        let read = host.recv_into(&mut bytes).unwrap().unwrap();
        assert_eq!(&bytes[..read], b"stream");
    }

    #[test]
    fn nfr1_a_connection_waits_with_what_the_guest_wrote_for_whoever_serves_it() {
        use std::io::{Read, Write};
        let name = fresh_name();
        let user = current_user_sid().unwrap();
        let link = LinkListener::bind(&name, &user, None, LinkForm::Bytes).unwrap();
        let (pass, passed) = std::sync::mpsc::channel();
        let mut listener = PassingListener::new(link, move |handle| pass.send(handle).unwrap());
        let mut guest = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\{name}"))
            .unwrap();
        guest.write_all(b"stream").unwrap();
        // The listener itself serves nothing.
        assert!(matches!(
            listener.accept(Some(Duration::from_millis(200))),
            Err(dsa_transport::TransportError::Timeout)
        ));
        drop(listener);
        let mut host = given_stream(passed.try_recv().unwrap()).unwrap();
        let mut bytes = [0; 16];
        let read = host.recv_into(&mut bytes).unwrap().unwrap();
        assert_eq!(&bytes[..read], b"stream");
        host.send(b"answer").unwrap();
        let mut answer = [0; 6];
        guest.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"answer");
    }

    #[test]
    fn pr1_the_services_pipe_lets_in_the_kernels_process_alone() {
        use dsa_host_windows::guest_address::{listen_as_service, pipe_name, Form, GuestAddress};
        use dsa_host_windows::guest_listener::GuestSlot;
        use dsa_host_windows::guid::Guid;
        use std::io::{Read, Write};
        let user = current_user_sid().unwrap();
        let kernel = Guid::new(std::process::id(), 1, 2, [3; 8]);
        let guest = GuestAddress::Kernel(kernel, dsa_host_windows::compositor::current_session());
        let slot = GuestSlot::with(Some(guest));
        let mut listener = listen_as_service(&slot, &user, guest, "control", Form::Bytes).unwrap();
        let connect = || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\{}", pipe_name(kernel, "control")))
                .unwrap()
        };
        // Another process of the same user is let go of, and nothing is taken from it.
        slot.set_process(std::process::id() + 1);
        let mut other = connect();
        let refused = listener.accept(Some(Duration::from_millis(300)));
        assert!(matches!(
            refused,
            Err(dsa_transport::TransportError::Timeout)
        ));
        assert!(!matches!(other.read(&mut [0]), Ok(1..)));
        // The kernel may be there before it is known which process it is.
        slot.set(None);
        slot.set(Some(guest));
        let mut guest = connect();
        guest.write_all(b"kernel").unwrap();
        let later = slot.clone();
        let told = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            later.set_process(std::process::id());
        });
        let mut host = listener.accept(Some(Duration::from_secs(10))).unwrap();
        told.join().unwrap();
        let mut bytes = [0; 16];
        let read = host.recv_into(&mut bytes).unwrap().unwrap();
        assert_eq!(&bytes[..read], b"kernel");
    }

    /// Set for the run of the test below that is in the container.
    const PIPE: &str = "DSA_TEST_PIPE_FROM_THE_CONTAINER";

    #[test]
    fn fr52_only_the_kernels_container_is_let_into_the_pipe() {
        use dsx_process::contain::Container;
        use std::io::{ErrorKind, Write};
        let open = |name: &str| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\{name}"))
        };
        if let Ok(names) = std::env::var(PIPE) {
            let (for_it, for_the_user) = names.split_once(' ').unwrap();
            open(for_it).unwrap().write_all(b"inside").unwrap();
            let refused = open(for_the_user).unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
            return;
        }
        let container_name = format!("dsa.test.link.{}", std::process::id());
        let container = Container::open(&container_name).unwrap();
        let user = current_user_sid().unwrap();
        let sid = Container::identity(&container_name).unwrap();
        let (name, other) = (fresh_name(), fresh_name());
        let inside = Inside {
            session: dsa_host_windows::compositor::current_session(),
            container: &sid,
        };
        let mut listener = LinkListener::bind(&name, &user, Some(inside), LinkForm::Bytes).unwrap();
        let _other = LinkListener::bind(&other, &user, None, LinkForm::Bytes).unwrap();
        let program = std::env::current_exe().unwrap();
        let folder = program.parent().unwrap();
        container.admit(folder).unwrap();
        std::env::set_var(PIPE, format!("{name} {other}"));
        let test = "link::fr52_only_the_kernels_container_is_let_into_the_pipe";
        let started = container.start(&program, &["--exact", test]);
        std::env::remove_var(PIPE);
        let heard = listener
            .accept(Some(Duration::from_secs(30)))
            .and_then(|mut host| {
                let mut bytes = [0; 16];
                let read = host.recv_into(&mut bytes).unwrap()?;
                Ok(bytes[..read].to_vec())
            });
        let ended = started.and_then(|inside| inside.wait());
        container.dismiss(folder).unwrap();
        Container::remove(&container_name).unwrap();
        assert_eq!(ended.unwrap(), 0, "the run inside the container failed");
        assert_eq!(heard.unwrap(), b"inside");
    }

    #[test]
    fn pr1_no_other_process_listens_as_the_service() {
        // The kernel tells the service's pipe from another process's by whose it is.
        // An administrator's elevated program may name any owner, and may change the service too.
        let system = "S-1-5-18";
        if dsa_host_windows::vulkan_driver::runs_elevated() {
            return;
        }
        let listener = LinkListener::bind(&fresh_name(), system, None, LinkForm::Messages);
        assert!(listener.is_err());
    }
}

#[test]
fn pr5_the_service_learns_the_clients_user_from_windows() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let _client = NamedPipeConnector { name }
        .connect(Duration::from_secs(5))
        .unwrap();
    let (_, peer) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    let expected = dsa_host_windows::pipe::current_user_sid().unwrap();
    assert_eq!(peer.user, expected);
}

#[test]
fn pr1_the_service_learns_the_clients_process_from_windows() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let client = NamedPipeConnector { name }
        .connect(Duration::from_secs(5))
        .unwrap();
    let (connection, _) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    // Both ends are this process here: each end names the other's process, not its own end.
    assert_eq!(connection.peer_process(), Some(std::process::id()));
    assert_eq!(client.peer_process(), Some(std::process::id()));
}

#[test]
fn fr17_the_service_learns_whether_the_client_is_an_administrator() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let _client = NamedPipeConnector { name }
        .connect(Duration::from_secs(5))
        .unwrap();
    let (_, peer) = listener.accept(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(
        peer.administrator,
        dsa_host_windows::pipe::current_process_is_administrator()
    );
}

/// A client that gives up (a `dsa` whose answer did not come in time) and goes before the
/// service accepts it must not end the service's listening: the next client is accepted.
#[test]
fn nfr5_a_client_that_left_before_it_was_accepted_leaves_the_pipe_listening() {
    let name = fresh_name();
    let mut listener = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    let left = NamedPipeConnector { name: name.clone() }
        .connect(Duration::from_secs(5))
        .unwrap();
    drop(left);
    let next = std::thread::spawn(move || {
        let mut client = NamedPipeConnector { name }
            .connect(Duration::from_secs(5))
            .expect("the pipe is still there for the next client");
        client.send(b"next").unwrap();
        client
    });
    let (mut accepted, _) = listener
        .accept(Some(Duration::from_secs(5)))
        .expect("the listener goes on after a client that left");
    assert_eq!(
        accepted.recv(Some(Duration::from_secs(5))).unwrap(),
        b"next"
    );
    drop(next.join().unwrap());
}

#[test]
fn pr5_a_second_server_cannot_take_over_the_name() {
    let name = fresh_name();
    let _first = NamedPipeListener::bind(&name, TEST_SDDL).unwrap();
    assert!(NamedPipeListener::bind(&name, TEST_SDDL).is_err());
}

#[test]
fn pr5_an_invalid_security_descriptor_is_refused() {
    assert!(NamedPipeListener::bind(&fresh_name(), "not sddl").is_err());
    assert!(DEFAULT_PIPE_SDDL.starts_with("D:P"));
}

/// The window manager sends each app window its frames from one thread while another waits
/// for what the window says back, over one pipe.
#[test]
fn pr1_a_pipe_sends_from_a_clone_while_another_thread_receives() {
    let (mut listener, mut connector) = pipe_pair();
    let mut near = connector.connect(Duration::from_secs(5)).unwrap();
    let mut far = listener.accept(Some(Duration::from_secs(5))).unwrap();
    let mut sender = near
        .try_clone_sender()
        .expect("a pipe can share its handle");
    let reader = std::thread::spawn(move || near.recv(Some(Duration::from_secs(5))));
    std::thread::sleep(Duration::from_millis(50));
    let started = std::time::Instant::now();
    sender.send(b"frame").unwrap();
    assert_eq!(far.recv(Some(Duration::from_secs(5))).unwrap(), b"frame");
    assert!(started.elapsed() < Duration::from_secs(1));
    far.send(b"presented").unwrap();
    assert_eq!(reader.join().unwrap().unwrap(), b"presented");
}

#[test]
fn nfr3_a_client_waits_for_the_pipe_to_listen_and_not_on_a_timer() {
    use dsa_host_core::follower::ServiceStarts;
    use std::time::Instant;
    let name = fresh_name();
    let mut starts = PipeStarts::new(&name);
    let stop = dsa_transport::Stop::new();
    // No listener: the wait lasts until its deadline, and says nothing came.
    starts.arm();
    let deadline = Instant::now() + Duration::from_millis(300);
    assert!(!starts.wait_until(&stop, deadline));
    assert!(Instant::now() >= deadline);
    // A listener that comes ends the wait as it binds the pipe.
    starts.arm();
    let binding = {
        let name = name.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            NamedPipeListener::bind(&name, TEST_SDDL).expect("creating the pipe")
        })
    };
    let started = Instant::now();
    assert!(starts.wait_until(&stop, started + Duration::from_secs(10)));
    assert!(started.elapsed() < Duration::from_secs(5));
    let listener = binding.join().unwrap();
    // While it listens, a client that armed after it was told already tries at once; one
    // that armed and found it gone waits for the next.
    drop(listener);
    starts.arm();
    let deadline = Instant::now() + Duration::from_millis(200);
    assert!(!starts.wait_until(&stop, deadline));
}
