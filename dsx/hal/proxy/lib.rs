//! The host's proxy, for the programs of the guest.
//!
//! A host says for each destination whether a connection goes through a proxy and through which
//! (a setting, or a script its administrator gives it), and its own programs ask it each time.
//! The guest's programs know of one proxy for everything. So they are told of one in the guest,
//! which is this: it hears where a program wants to go, as any HTTP proxy does, has the host say
//! what is on the way there ([`host::ways`]), and goes that way.
//!
//! One connection of the program's is one connection of the host's, to the proxy or to the
//! destination itself. This makes it and says the first word ([`reach`]), and what is made then
//! carries the rest by itself: nothing here copies what goes over it.

#[cfg_attr(windows, path = "host.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "host.linux.rs")]
#[cfg_attr(target_os = "macos", path = "host.macos.rs")]
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    path = "host.rs"
)]
pub mod host;
mod request;
pub mod settings;
pub mod sign;

use request::Request;
use sign::{Scheme, Signer};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

/// What is on the way to a destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// Nothing.
    Direct,
    /// A proxy that speaks HTTP, at a name or an address, and a port.
    Http(String, u16),
    /// A proxy that speaks SOCKS 5.
    Socks(String, u16),
}

/// The longest beginning of a request or an answer that this reads.
pub const LONGEST: usize = 32 * 1024;

/// How long a proxy may take for each word of the first exchange. It connects to the destination
/// meanwhile, for which a host gives up after about 20 seconds.
const PATIENCE: Duration = Duration::from_secs(60);

/// What became of a request.
pub struct Reached {
    /// The connection that the program's is one with from here on. Without one, the program's
    /// ends after what it is told.
    pub stream: Option<TcpStream>,
    /// What the program is told first.
    pub told: Vec<u8>,
}

impl Reached {
    /// The program's connection goes over `stream` from here on, after it is told `told`.
    fn over(stream: TcpStream, told: Vec<u8>) -> Self {
        Self {
            stream: Some(stream),
            told,
        }
    }

    fn refused(status: &str) -> Self {
        Self {
            stream: None,
            told: format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                .into_bytes(),
        }
    }
}

/// Where the beginning of a request or an answer ends in `bytes`, after its empty line.
pub fn end_of_head(bytes: &[u8]) -> Option<usize> {
    (bytes.windows(4).position(|four| four == b"\r\n\r\n")).map(|at| at + 4)
}

/// Goes where the request that begins with `head` wants to, the way that `ways` says for its
/// address. What the program sends after the head is not for this: it goes over what is made. A
/// proxy that asks who the user is hears nothing from here: the program is told that it asked.
pub fn reach(head: &[u8], ways: impl FnOnce(&str) -> Vec<Way>) -> Reached {
    reach_signed(head, ways, &sign::Nobody)
}

/// [`reach`], where a proxy that asks for the user's own sign-in has it from `signer`, as the
/// host's programs have it for such a proxy without asking the user. One that asks for a name and
/// a password, which the host's programs ask the user for, is the program's to answer.
pub fn reach_signed(
    head: &[u8],
    ways: impl FnOnce(&str) -> Vec<Way>,
    signer: &dyn Signer,
) -> Reached {
    reach_guarded(head, ways, signer, &|_| false)
}

/// Whether nothing of the guest's may connect to an address: this process asks it where the
/// host does not refuse such a connection itself.
pub type Refuses<'a> = &'a dyn Fn(SocketAddr) -> bool;

/// [`reach_signed`], connecting to no address that `refuses` names, be it the destination's or a
/// proxy's.
pub fn reach_guarded(
    head: &[u8],
    ways: impl FnOnce(&str) -> Vec<Way>,
    signer: &dyn Signer,
    refuses: Refuses,
) -> Reached {
    let Some(request) = Request::read(head) else {
        return Reached::refused("400 Bad Request");
    };
    let mut status = "502 Bad Gateway";
    for way in ways(&request.url) {
        match go(&request, &way, signer, refuses) {
            Ok(reached) => return reached,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => status = "403 Forbidden",
            Err(error) if error.kind() == ErrorKind::TimedOut => status = "504 Gateway Timeout",
            Err(_) => {}
        }
    }
    Reached::refused(status)
}

fn go(request: &Request, way: &Way, signer: &dyn Signer, refuses: Refuses) -> io::Result<Reached> {
    const MADE: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
    let (mut stream, told) = match way {
        Way::Direct => (
            connect((request.host.as_str(), request.port), true, refuses)?,
            MADE.to_vec(),
        ),
        Way::Socks(host, port) => {
            let mut stream = connect((host.as_str(), *port), false, refuses)?;
            socks(&mut stream, &request.host, request.port)?;
            (stream, MADE.to_vec())
        }
        Way::Http(host, port) => return through(request, (host.as_str(), *port), signer, refuses),
    };
    stream.set_read_timeout(None)?;
    if request.tunnel {
        return Ok(Reached::over(stream, told));
    }
    stream.write_all(&request.for_origin())?;
    Ok(Reached::over(stream, Vec::new()))
}

/// The proxies that asked this process for the user's sign-in, and how. A request for something
/// that a destination has is handed over before the proxy answers (the program sends what comes
/// after its head itself), so the sign-in is given to such a proxy at once from then on.
static ASKING: Mutex<Vec<(String, u16, Scheme)>> = Mutex::new(Vec::new());

fn asking(proxy: (&str, u16)) -> Option<Scheme> {
    let asking = ASKING.lock().unwrap_or_else(|held| held.into_inner());
    (asking.iter())
        .find(|(host, port, _)| (host.as_str(), *port) == proxy)
        .map(|(_, _, scheme)| *scheme)
}

fn asks(proxy: (&str, u16), scheme: Scheme) {
    let mut asking = ASKING.lock().unwrap_or_else(|held| held.into_inner());
    asking.retain(|(host, port, _)| (host.as_str(), *port) != proxy);
    asking.push((proxy.0.to_owned(), proxy.1, scheme));
}

/// How many steps of saying who the user is a proxy is given at most: NTLM takes two, Kerberos
/// one.
const STEPS: usize = 4;

/// Sends the request to an HTTP proxy, and says who the user is when it asks for the user's
/// sign-in.
///
/// What comes after a request's head is the program's to send, over the connection that is made,
/// and only once. So a proxy that has not asked yet hears such a request at once, and one that
/// may still ask hears a request for the same without it (`HEAD`) until it has the user's
/// sign-in. Every other request's answer is read here first, as it may be the proxy asking.
fn through(
    request: &Request,
    proxy: (&str, u16),
    signer: &dyn Signer,
    refuses: Refuses,
) -> io::Result<Reached> {
    let mut stream = connect(proxy, false, refuses)?;
    let carries = !request.tunnel && request.has_body();
    // The program may say who it is itself.
    let mut signing = match asking(proxy).filter(|_| !request.signs()) {
        Some(scheme) => signer.begin(scheme, proxy.0).ok().map(|it| (scheme, it)),
        None => None,
    };
    let mut said = Vec::new();
    let mut unsigned = false;
    for _ in 0..STEPS {
        let token = match signing
            .as_mut()
            .map(|(scheme, steps)| (*scheme, steps.next(&said)))
        {
            Some((scheme, Ok(token))) => Some((scheme, token)),
            // Without the user's sign-in the proxy says itself what it wants, to the program.
            Some((_, Err(_))) if said.is_empty() => {
                signing = None;
                unsigned = true;
                None
            }
            Some((_, Err(error))) => return Err(error),
            None => None,
        };
        let last = token.as_ref().is_none_or(|(_, token)| token.done);
        let stands_in = carries && !last;
        stream.write_all(&match &token {
            None => request.for_proxy(),
            Some((scheme, token)) => {
                let authorization = format!("{} {}", scheme.name(), sign::encode(&token.bytes));
                match stands_in {
                    true => request.stand_in(&authorization),
                    false => request.for_proxy_signed(&authorization, last),
                }
            }
        })?;
        if carries && last {
            stream.set_read_timeout(None)?;
            return Ok(Reached::over(stream, Vec::new()));
        }
        if !request.tunnel {
            // Whoever answers takes the time it takes.
            stream.set_read_timeout(None)?;
        }
        // Also when it says no: why is for the program to read.
        let told = answer(&mut stream)?;
        let offered = asked(&told);
        let next = match (&signing, offered) {
            (_, None) if stands_in && told.get(9..12) != Some(&b"407"[..]) => {
                // It let the one in place of the program's through, which goes now. ("HTTP/1.1 "
                // is nine bytes before the status.)
                stream.write_all(&request.for_proxy())?;
                stream.set_read_timeout(None)?;
                return Ok(Reached::over(stream, Vec::new()));
            }
            (_, None) => None,
            // A proxy that is told nothing new after this is the program's to answer.
            (Some((scheme, _)), Some(offered)) => (offered.into_iter())
                .find(|(it, _)| it == scheme)
                .map(|(_, said)| said)
                .filter(|said| !said.is_empty()),
            (None, Some(_)) if request.signs() || unsigned => None,
            (None, Some(offered)) => {
                signing = (offered.into_iter())
                    .find_map(|(scheme, _)| Some((scheme, signer.begin(scheme, proxy.0).ok()?)));
                if let Some((scheme, _)) = &signing {
                    asks(proxy, *scheme);
                }
                signing.as_ref().map(|_| Vec::new())
            }
        };
        let Some(next) = next else {
            if stands_in {
                // The proxy's own answer, to the request that stood in for the program's: the
                // program hears it, and its own request goes nowhere, as what comes after its
                // head would be no request to the proxy.
                return Ok(Reached {
                    stream: None,
                    told: alone(&told),
                });
            }
            stream.set_read_timeout(None)?;
            return Ok(Reached::over(stream, told));
        };
        // A request of the program's own other than a tunnel asked for the connection to end.
        let kept = request.tunnel || (token.is_some() && !last);
        // A proxy that ends the connection hears the first step over a new one; the others
        // belong to the connection they began on.
        stream = match kept && passed(&mut stream, &told, stands_in)? {
            true => stream,
            false if next.is_empty() => connect(proxy, false, refuses)?,
            false => return Err(ErrorKind::ConnectionAborted.into()),
        };
        said = next;
    }
    Err(ErrorKind::PermissionDenied.into())
}

/// An answer to `HEAD` as the answer to a request that ends after it: what it says of a body
/// that never comes, and of the connection, is said for none and for an end.
fn alone(told: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(told);
    let mut lines = text.trim_end_matches("\r\n").split("\r\n");
    let mut head = lines.next().unwrap_or_default().to_owned();
    head.push_str("\r\n");
    let fields = [
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Proxy-Connection",
        "Keep-Alive",
    ];
    for line in lines {
        let name = line.split(':').next().unwrap_or_default().trim();
        if !fields.iter().any(|it| name.eq_ignore_ascii_case(it)) {
            head.extend([line, "\r\n"]);
        }
    }
    head.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    head.into_bytes()
}

/// The schemes of the user's own sign-in that a proxy's answer asks for, most wanted first, and
/// what it said with each. `None` when it asks for none.
fn asked(told: &[u8]) -> Option<Vec<(Scheme, Vec<u8>)>> {
    let text = std::str::from_utf8(told).ok()?;
    let mut lines = text.split("\r\n");
    if lines.next()?.split(' ').nth(1)? != "407" {
        return None;
    }
    let mut offered = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("Proxy-Authenticate") {
            continue;
        }
        for value in value.split(',') {
            let mut words = value.split_whitespace();
            let scheme = match words.next() {
                Some(it) if it.eq_ignore_ascii_case("Negotiate") => Scheme::Negotiate,
                Some(it) if it.eq_ignore_ascii_case("NTLM") => Scheme::Ntlm,
                _ => continue,
            };
            let said = match words.next() {
                Some(word) => sign::decode(word)?,
                None => Vec::new(),
            };
            offered.push((scheme, said));
        }
    }
    offered.sort_by_key(|(scheme, _)| *scheme != Scheme::Negotiate);
    (!offered.is_empty()).then_some(offered)
}

/// Reads what came after the head of an answer that asked who the user is, so that the
/// connection can carry the next request. Whether it can. An answer to `HEAD` has nothing after
/// its head, whatever its fields say.
fn passed(stream: &mut TcpStream, told: &[u8], to_head: bool) -> io::Result<bool> {
    let text = String::from_utf8_lossy(told);
    let field = |wanted: &str| {
        text.split("\r\n").skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim().eq_ignore_ascii_case(wanted)).then(|| value.trim().to_owned())
        })
    };
    let closes = (field("Connection")
        .into_iter()
        .chain(field("Proxy-Connection")))
    .any(|value| value.eq_ignore_ascii_case("close"));
    if closes || text.starts_with("HTTP/1.0") {
        return Ok(false);
    }
    if to_head {
        return Ok(true);
    }
    let Some(length) = field("Content-Length").and_then(|value| value.parse::<u64>().ok()) else {
        return Ok(false);
    };
    if length > LONGEST as u64 {
        return Ok(false);
    }
    stream.set_read_timeout(Some(PATIENCE))?;
    io::copy(&mut (&*stream).take(length), &mut io::sink())?;
    Ok(true)
}

/// Connects to the first of the addresses that answers. One that is `theirs` is the program's
/// choice, and not this computer itself: that is the guest to the program, and not the host. None
/// is one that `refuses` names.
fn connect(to: impl ToSocketAddrs, theirs: bool, refuses: Refuses) -> io::Result<TcpStream> {
    let mut last = ErrorKind::NotFound.into();
    for address in to.to_socket_addrs()? {
        if theirs && is_here(address) || refuses(address) {
            last = ErrorKind::PermissionDenied.into();
            continue;
        }
        match TcpStream::connect(address) {
            Ok(stream) => {
                stream.set_read_timeout(Some(PATIENCE))?;
                // The first words are waited for, each way.
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn is_here(address: SocketAddr) -> bool {
    let address = match address.ip() {
        IpAddr::V6(it) => it.to_ipv4_mapped().map_or(IpAddr::V6(it), IpAddr::V4),
        it => it,
    };
    address.is_loopback() || address.is_unspecified()
}

/// Reads the beginning of an answer, and nothing after it.
fn answer(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut seen = [0; 4096];
    loop {
        let count = stream.peek(&mut seen)?;
        if count == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let before = head.len();
        head.extend_from_slice(&seen[..count]);
        let end = end_of_head(&head);
        head.truncate(end.unwrap_or(head.len()));
        // It is there, as it was just seen.
        stream.read_exact(&mut seen[..head.len() - before])?;
        if end.is_some() {
            return Ok(head);
        }
        if head.len() > LONGEST {
            return Err(ErrorKind::InvalidData.into());
        }
    }
}

/// Has a SOCKS 5 proxy connect to the destination, by its name when it has one.
fn socks(stream: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    const VERSION: u8 = 5;
    // One way to say who asks: not at all.
    stream.write_all(&[VERSION, 1, 0])?;
    let mut chosen = [0; 2];
    stream.read_exact(&mut chosen)?;
    if chosen != [VERSION, 0] {
        return Err(ErrorKind::Unsupported.into());
    }
    let mut asked = vec![VERSION, 1, 0];
    match host.parse() {
        Ok(IpAddr::V4(it)) => {
            asked.push(1);
            asked.extend(it.octets());
        }
        Ok(IpAddr::V6(it)) => {
            asked.push(4);
            asked.extend(it.octets());
        }
        Err(_) => {
            let length = u8::try_from(host.len()).map_err(|_| ErrorKind::InvalidInput)?;
            asked.extend([3, length]);
            asked.extend(host.as_bytes());
        }
    }
    asked.extend(port.to_be_bytes());
    stream.write_all(&asked)?;
    let mut told = [0; 4];
    stream.read_exact(&mut told)?;
    if told[1] != 0 {
        return Err(ErrorKind::ConnectionRefused.into());
    }
    // The address it has there, which nobody asks for, and its port.
    let rest = match told[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut length = [0];
            stream.read_exact(&mut length)?;
            length[0].into()
        }
        _ => return Err(ErrorKind::InvalidData.into()),
    };
    stream.read_exact(&mut vec![0; rest + 2])
}
