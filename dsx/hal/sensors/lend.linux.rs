//! An IIO buffer lent by the host's service over its Unix socket: the Linux sensors'
//! [`BufferLender`] for a program that may not set a buffer up itself.
//!
//! Setting an IIO device's buffer up writes files only root may write (its scan elements, its
//! trigger, `buffer/enable`), and its device node is root's alone. The host's service does that
//! and hands the open node over its socket (`SCM_RIGHTS`), with the frame that says it is open.
//! The connection then stays open as the lease: a new rate goes over it, and its end has the
//! service turn the buffer off.
//!
//! The frames are those of every connection that carries descriptors
//! ([`dsx_transport::fd_frames`]), and the handshake and the messages are the service's own
//! protocol.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dsx_protocol::host_api::types::{
    envelope::Body, Envelope, OpenSensorBuffer, Role, SetSensorBufferRate,
};
use dsx_transport::fd_frames::FdConnection;
use dsx_transport::Connection;

use super::{BufferLease, BufferLender, LentBuffer};

/// How long the service has to answer.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// The host's service that lends IIO buffers at its socket, or none.
pub struct SocketLender {
    socket: Option<PathBuf>,
    build: String,
}

impl SocketLender {
    /// The service at `socket`; with `None` every buffer is refused, and the sensors read what
    /// they can without one. `build` names this program in the handshake.
    pub fn new(socket: Option<PathBuf>, build: String) -> SocketLender {
        SocketLender { socket, build }
    }
}

impl BufferLender for SocketLender {
    fn borrow(
        &self,
        device: &Path,
        channels: &[&str],
        interval: Duration,
    ) -> Result<LentBuffer, String> {
        let socket = self
            .socket
            .as_deref()
            .ok_or("no service lends IIO buffers to this program")?;
        let request = open_request(device, channels, interval)
            .ok_or_else(|| format!("{} is not an IIO device", device.display()))?;
        let stream = UnixStream::connect(socket)
            .map_err(|e| format!("cannot reach the service at {}: {e}", socket.display()))?;
        // The device node, with the answer.
        let mut connection = FdConnection::taking(stream, 1)
            .map_err(|e| format!("cannot use the service's socket: {e}"))?;
        let hello = dsx_protocol::host_api::local_hello(Role::Client, &self.build);
        dsx_protocol::host_api::client_connect(&mut connection, &hello, ANSWER_TIME)
            .map_err(|e| format!("the service did not take the connection: {e:?}"))?;
        dsx_protocol::host_api::send(&mut connection, request)
            .map_err(|e| format!("cannot ask the service: {e:?}"))?;
        let frame = connection
            .recv(Some(ANSWER_TIME))
            .map_err(|e| format!("the service did not answer: {e:?}"))?;
        match lend_answer(&frame) {
            LendAnswer::Opened => {
                let node = connection
                    .fds()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .ok_or("the service said the buffer is open but sent no device node")?;
                Ok(LentBuffer {
                    node,
                    lease: Box::new(SocketLease(connection)),
                })
            }
            LendAnswer::Refused(detail) => Err(detail),
            LendAnswer::Unexpected => Err("the service answered with something else".into()),
        }
    }
}

/// The connection a buffer was lent on: its end has the service turn the buffer off.
struct SocketLease(FdConnection);

impl BufferLease for SocketLease {
    fn set_rate(&mut self, interval: Duration) -> Result<(), String> {
        dsx_protocol::host_api::send(
            &mut self.0,
            Body::SetSensorBufferRate(SetSensorBufferRate {
                interval_us: interval_us(interval),
            }),
        )
        .map_err(|e| format!("cannot tell the service the new rate: {e:?}"))
    }
}

impl Drop for SocketLease {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// What the service said to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LendAnswer {
    Opened,
    Refused(String),
    Unexpected,
}

/// What a frame from the service says.
pub fn lend_answer(frame: &[u8]) -> LendAnswer {
    match dsx_protocol::host_api::decode(frame) {
        Ok(Envelope {
            body: Some(Body::SensorBufferOpened(_)),
        }) => LendAnswer::Opened,
        Ok(Envelope {
            body: Some(Body::SensorBufferRefused(refused)),
        }) => LendAnswer::Refused(refused.detail),
        _ => LendAnswer::Unexpected,
    }
}

/// The request for the device folder `device` and its scan elements `channels`.
pub fn open_request(device: &Path, channels: &[&str], interval: Duration) -> Option<Body> {
    let name = device.file_name()?.to_str()?.to_string();
    Some(Body::OpenSensorBuffer(OpenSensorBuffer {
        device: name,
        channels: channels.iter().map(|c| (*c).to_string()).collect(),
        interval_us: interval_us(interval),
    }))
}

/// An interval as the service takes it, at least a microsecond.
pub fn interval_us(interval: Duration) -> u32 {
    interval.as_micros().clamp(1, u128::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixListener;

    #[test]
    fn fr49_a_buffer_is_asked_for_by_its_device_folders_name() {
        let body = open_request(
            Path::new("/sys/bus/iio/devices/iio:device3"),
            &["in_angl0"],
            Duration::from_millis(100),
        )
        .unwrap();
        let Body::OpenSensorBuffer(request) = body else {
            panic!("not a request");
        };
        assert_eq!(request.device, "iio:device3");
        assert_eq!(request.channels, vec!["in_angl0".to_string()]);
        assert_eq!(request.interval_us, 100_000);
        assert_eq!(interval_us(Duration::ZERO), 1);
    }

    #[test]
    fn fr49_without_a_service_no_buffer_is_lent() {
        let lender = SocketLender::new(None, "test".into());
        assert!(lender
            .borrow(
                Path::new("/sys/bus/iio/devices/iio:device0"),
                &[],
                Duration::ZERO
            )
            .is_err());
    }

    /// Whether the lender takes the answer of a service that sends `nodes` descriptors with it.
    fn borrowed(name: &str, nodes: usize) -> Result<(), String> {
        let socket =
            std::env::temp_dir().join(format!("dsx-lend-{name}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let service = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut connection = FdConnection::new(stream).unwrap();
            let hello = dsx_protocol::host_api::local_hello(Role::Service, "test");
            dsx_protocol::host_api::service_accept(&mut connection, &hello, ANSWER_TIME).unwrap();
            connection.recv(Some(ANSWER_TIME)).unwrap();
            let opened = dsx_protocol::host_api::encode(&Envelope {
                body: Some(Body::SensorBufferOpened(Default::default())),
            });
            let node = std::fs::File::open("/dev/null").unwrap();
            connection
                .sender()
                .send_with_fds(&opened, &vec![node.as_fd(); nodes])
                .unwrap();
            // Until the lender is done with the answer.
            let _ = connection.recv(Some(ANSWER_TIME));
        });
        let lent = SocketLender::new(Some(socket.clone()), "test".into()).borrow(
            Path::new("/sys/bus/iio/devices/iio:device0"),
            &["in_angl0"],
            Duration::from_millis(100),
        );
        let _ = std::fs::remove_file(&socket);
        // The lease ends the connection, which the service waits for.
        let lent = lent.map(drop);
        service.join().unwrap();
        lent
    }

    #[test]
    fn fr49_the_node_comes_with_the_frame_that_says_the_buffer_is_open() {
        borrowed("one", 1).unwrap();
    }

    #[test]
    fn nfr5_an_answer_with_other_descriptors_than_the_node_is_refused() {
        assert!(borrowed("none", 0).is_err());
        assert!(borrowed("two", 2).is_err());
    }
}
