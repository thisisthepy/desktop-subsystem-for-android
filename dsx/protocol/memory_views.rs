//! The exchange over which a process tells the service where it shows memory that the guest's
//! processes share, so that the service counts each such page once (`MemoryViewsQuery`,
//! `MemoryViews` in `host_api.proto`).
//!
//! The process connects to the service, both say the local API's handshake, and the process
//! then waits: it says nothing until it is asked. The service asks only when a memory report is
//! asked for, and the process answers what it shows at that moment. Nothing waits on a timer
//! meanwhile: the process sleeps in a read until a question comes or the connection ends.

use std::time::Duration;

use dsx_transport::{Connection, TransportError};

use crate::host_api::{client_connect, decode, encode, local_hello, service_accept, types};
use types::envelope::Body;
use types::Role;

/// How long either side waits for the other's handshake, and the service for an answer: a
/// process that is there answers at once, from what it has in memory.
pub const WAIT: Duration = Duration::from_secs(10);

/// The process's side: says the handshake on `connection`, then answers each question with what
/// `views` says, until the connection ends. Frames it cannot read are logged and dropped.
pub fn answer(
    mut connection: Box<dyn Connection>,
    build: &str,
    views: &dyn Fn() -> types::MemoryViews,
    log: &dyn Fn(&str),
) {
    let local = local_hello(Role::Client, build);
    if let Err(why) = client_connect(&mut *connection, &local, WAIT) {
        log(&format!(
            "memory views: the service did not take this process's answers: {why}"
        ));
        return;
    }
    serve(connection, views, log);
}

/// As [`answer`], over a connection to the service's local API: says the handshake, asks the
/// service to keep the connection for its questions (`ServeMemoryViews`), and answers them.
/// True when the service took the connection and it has ended since; false when the service
/// did not take it, which it will not until it starts again.
pub fn offer(
    mut connection: Box<dyn Connection>,
    build: &str,
    views: &dyn Fn() -> types::MemoryViews,
    log: &dyn Fn(&str),
) -> bool {
    let local = local_hello(Role::Client, build);
    if let Err(why) = client_connect(&mut *connection, &local, WAIT) {
        log(&format!(
            "memory views: the service did not take this process's answers: {why}"
        ));
        return false;
    }
    let request = types::Envelope {
        body: Some(Body::Request(types::Request {
            id: 1,
            body: Some(types::request::Body::ServeMemoryViews(
                types::ServeMemoryViews {},
            )),
        })),
    };
    if connection.send(&encode(&request)).is_err() {
        return false;
    }
    let taken = connection
        .recv(Some(WAIT))
        .ok()
        .and_then(|frame| decode(&frame).ok())
        .and_then(|envelope| envelope.body);
    match taken {
        Some(Body::Response(types::Response {
            body: Some(types::response::Body::Done(_)),
            ..
        })) => {
            serve(connection, views, log);
            true
        }
        Some(Body::Response(types::Response {
            body: Some(types::response::Body::Error(error)),
            ..
        })) => {
            log(&format!(
                "memory views: the service does not ask this process: {}",
                error.detail
            ));
            false
        }
        _ => {
            log("memory views: the service did not say whether it asks this process");
            false
        }
    }
}

/// Answers each question that comes on `connection`, after the handshake, until it ends.
fn serve(
    mut connection: Box<dyn Connection>,
    views: &dyn Fn() -> types::MemoryViews,
    log: &dyn Fn(&str),
) {
    loop {
        let frame = match connection.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(_) => break,
        };
        match decode(&frame).map(|envelope| envelope.body) {
            Ok(Some(Body::MemoryViewsQuery(_))) => {
                let envelope = types::Envelope {
                    body: Some(Body::MemoryViews(views())),
                };
                if connection.send(&encode(&envelope)).is_err() {
                    break;
                }
            }
            Ok(_) => log("memory views: the service sent something other than a question"),
            Err(why) => log(&format!(
                "memory views: the service sent an unreadable frame: {why}"
            )),
        }
    }
    connection.close();
}

/// The service's side of the handshake on a connection a process opened.
pub fn accept(connection: &mut dyn Connection, build: &str) -> Result<(), String> {
    let local = local_hello(Role::Service, build);
    service_accept(connection, &local, WAIT)
        .map(drop)
        .map_err(|why| why.to_string())
}

/// Asks the process at the other end of `connection` where it shows shared memory now, and
/// waits at most [`WAIT`] for the answer.
pub fn ask(connection: &mut dyn Connection) -> Result<types::MemoryViews, String> {
    let question = types::Envelope {
        body: Some(Body::MemoryViewsQuery(types::MemoryViewsQuery {})),
    };
    connection
        .send(&encode(&question))
        .map_err(|why| format!("the question could not be sent: {why}"))?;
    let frame = connection
        .recv(Some(WAIT))
        .map_err(|why| format!("no answer came: {why}"))?;
    match decode(&frame).map(|envelope| envelope.body) {
        Ok(Some(Body::MemoryViews(views))) => Ok(views),
        Ok(_) => Err("the answer was something other than memory views".into()),
        Err(why) => Err(format!("the answer could not be read: {why}")),
    }
}

/// What a run of pages shows, as the process that shows it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    /// The kernel's memory, from this place in it.
    KernelMemory(u64),
    /// The file the view is of, from this place in it.
    File(u64),
}

/// The views one process says it has, each `(address, length, what it shows)`, as the answer
/// carries them.
pub fn process_views(
    pid: u32,
    views: impl IntoIterator<Item = (u64, u64, Shows)>,
) -> types::ProcessMemoryViews {
    types::ProcessMemoryViews {
        pid,
        views: (views.into_iter())
            .map(|(address, length, shows)| {
                let (kind, offset) = match shows {
                    Shows::KernelMemory(at) => (types::MemoryViewKind::KernelMemory, at),
                    Shows::File(at) => (types::MemoryViewKind::File, at),
                };
                types::MemoryView {
                    address,
                    length,
                    kind: kind as i32,
                    offset,
                }
            })
            .collect(),
        unanswered: String::new(),
    }
}
