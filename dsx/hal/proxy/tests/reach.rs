//! Programs that speak to a proxy, to destinations that the host knows different ways to.

use dsx_proxy::sign::{decode, encode, serve, Remote, Scheme, Signer, Signing, Token};
use dsx_proxy::{end_of_head, reach, reach_guarded, reach_signed, Way};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};

/// Somebody who answers one connection.
fn somebody(answer: impl FnOnce(&mut TcpStream) + Send + 'static) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || answer(&mut listener.accept().unwrap().0));
    (address, thread)
}

fn head_of(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while end_of_head(&head).is_none() {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

fn rest_of(mut stream: TcpStream) -> String {
    let mut rest = String::new();
    stream.read_to_string(&mut rest).unwrap();
    rest
}

fn http(at: SocketAddr) -> Way {
    Way::Http(at.ip().to_string(), at.port())
}

#[test]
fn fr28_a_tunnel_goes_through_the_proxy_the_host_has_for_it() {
    let (proxy, answered) = somebody(|stream| {
        let head = head_of(stream);
        assert!(
            head.starts_with("CONNECT far.test:443 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("User-Agent: an app\r\n"), "{head}");
        // What the destination says at once is not lost.
        stream
            .write_all(b"HTTP/1.1 200 Fine\r\nVia: me\r\n\r\nhello")
            .unwrap();
        let mut said = [0; 4];
        stream.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"word");
    });
    let head = b"CONNECT far.test:443 HTTP/1.1\r\nHost: far.test:443\r\nUser-Agent: an app\r\n\r\n";
    let reached = reach(head, |url| {
        assert_eq!(url, "https://far.test:443/");
        vec![http(proxy)]
    });
    assert_eq!(reached.told, b"HTTP/1.1 200 Fine\r\nVia: me\r\n\r\n");
    let mut stream = reached.stream.unwrap();
    stream.write_all(b"word").unwrap();
    assert_eq!(rest_of(stream), "hello");
    answered.join().unwrap();
}

#[test]
fn fr28_a_proxy_that_refuses_says_so_to_the_program() {
    let (proxy, answered) = somebody(|stream| {
        head_of(stream);
        stream
            .write_all(b"HTTP/1.1 403 No\r\nContent-Length: 3\r\n\r\nwhy")
            .unwrap();
    });
    let reached = reach(b"CONNECT far.test:443 HTTP/1.1\r\n\r\n", |_| {
        vec![http(proxy)]
    });
    assert!(reached.told.starts_with(b"HTTP/1.1 403 No\r\n"));
    assert_eq!(rest_of(reached.stream.unwrap()), "why");
    answered.join().unwrap();
}

#[test]
fn fr28_a_request_through_the_proxy_is_the_only_one_of_its_connection() {
    let (proxy, answered) = somebody(|stream| {
        let head = head_of(stream);
        assert!(
            head.starts_with("POST http://far.test/a?b HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("Proxy-Authorization: me\r\n"), "{head}");
        assert!(head.ends_with("Connection: close\r\n\r\n"), "{head}");
        assert!(!head.contains("keep-alive"), "{head}");
        stream.write_all(b"HTTP/1.1 204 Done\r\n\r\n").unwrap();
    });
    let head = b"POST http://far.test/a?b HTTP/1.1\r\nHost: far.test\r\n\
        Proxy-Connection: keep-alive\r\nProxy-Authorization: me\r\nContent-Length: 0\r\n\r\n";
    let reached = reach(head, |url| {
        assert_eq!(url, "http://far.test:80/a?b");
        vec![http(proxy)]
    });
    // Its answer is read first, as it might have asked who the user is, and comes first.
    assert_eq!(reached.told, b"HTTP/1.1 204 Done\r\n\r\n");
    assert_eq!(rest_of(reached.stream.unwrap()), "");
    answered.join().unwrap();
}

#[test]
fn fr28_a_proxy_that_is_gone_is_passed_over_for_the_next() {
    let gone = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap()
    };
    let (proxy, answered) = somebody(|stream| {
        head_of(stream);
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
    });
    let reached = reach(b"CONNECT far.test:443 HTTP/1.1\r\n\r\n", |_| {
        vec![http(gone), http(proxy)]
    });
    assert!(reached.stream.is_some());
    answered.join().unwrap();
}

#[test]
fn fr28_a_socks_proxy_is_given_the_destinations_name() {
    let (proxy, answered) = somebody(|stream| {
        let mut asked = [0; 3];
        stream.read_exact(&mut asked).unwrap();
        assert_eq!(asked, [5, 1, 0]);
        stream.write_all(&[5, 0]).unwrap();
        let mut asked = [0; 15];
        stream.read_exact(&mut asked).unwrap();
        assert_eq!(&asked, b"\x05\x01\x00\x03\x08far.test\x00\x50");
        stream.write_all(&[5, 0, 0, 1, 10, 0, 0, 1, 0, 80]).unwrap();
        // The destination itself: it is asked for a path, and no word is for a proxy.
        let head = head_of(stream);
        assert!(
            head.starts_with("GET /a HTTP/1.1\r\nHost: far.test\r\n"),
            "{head}"
        );
        assert!(!head.contains("Proxy"), "{head}");
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nit").unwrap();
    });
    let head =
        b"GET http://far.test/a HTTP/1.1\r\nHost: far.test\r\nProxy-Authorization: me\r\n\r\n";
    let way = Way::Socks(proxy.ip().to_string(), proxy.port());
    let reached = reach(head, |_| vec![way]);
    assert!(reached.told.is_empty());
    assert_eq!(
        rest_of(reached.stream.unwrap()),
        "HTTP/1.1 200 OK\r\n\r\nit"
    );
    answered.join().unwrap();
}

#[test]
fn fr28_this_computer_is_not_reached_by_way_of_the_proxy() {
    let (here, _) = somebody(|_| {});
    for host in [
        "localhost",
        "127.0.0.1",
        "[::1]",
        "0.0.0.0",
        "[::ffff:127.0.0.1]",
    ] {
        let head = format!("CONNECT {host}:{} HTTP/1.1\r\n\r\n", here.port());
        let reached = reach(head.as_bytes(), |_| vec![Way::Direct]);
        assert!(reached.stream.is_none(), "{host}");
        assert!(reached.told.starts_with(b"HTTP/1.1 403 "), "{host}");
    }
}

#[test]
fn fr28_what_is_no_request_to_a_proxy_is_told_so() {
    for head in [
        "GET / HTTP/1.1\r\n\r\n",
        "CONNECT far.test HTTP/1.1\r\n\r\n",
        "CONNECT :443 HTTP/1.1\r\n\r\n",
        "GET https://far.test/ HTTP/1.1\r\n\r\n",
        "GET http://far.test/ HTTP/1.1\r\nno field\r\n\r\n",
        "\u{16}\u{3}\u{1}\r\n\r\n",
    ] {
        let reached = reach(head.as_bytes(), |_| panic!("{head:?} has no way"));
        assert!(reached.stream.is_none());
        assert!(reached.told.starts_with(b"HTTP/1.1 400 "), "{head:?}");
    }
}

/// Signs as NTLM does, in two steps: what it says first, then its answer to the proxy's
/// challenge.
struct Twice;

struct Steps;

impl Signing for Steps {
    fn next(&mut self, said: &[u8]) -> io::Result<Token> {
        match said {
            b"" => Ok(Token {
                bytes: b"first".to_vec(),
                done: false,
            }),
            b"challenge" => Ok(Token {
                bytes: b"answer".to_vec(),
                done: true,
            }),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

impl Signer for Twice {
    fn begin(&self, scheme: Scheme, proxy: &str) -> io::Result<Box<dyn Signing>> {
        assert_eq!(scheme, Scheme::Ntlm);
        assert!(proxy.starts_with("127.0.0."), "{proxy}");
        Ok(Box::new(Steps))
    }
}

/// What a proxy that wants the user's sign-in says to a request that has none of it yet, and
/// the challenge that follows the first step.
const ASKS: &[u8] = b"HTTP/1.1 407 Who\r\nProxy-Authenticate: Basic realm=\"x\"\r\n\
    Proxy-Authenticate: NTLM\r\nConnection: close\r\nContent-Length: 3\r\n\r\nwho";
fn challenge() -> String {
    format!(
        "HTTP/1.1 407 Who\r\nProxy-Authenticate: NTLM {}\r\nContent-Length: 0\r\n\r\n",
        encode(b"challenge")
    )
}

/// Asks who the user is for `request` on the next connection to `listener` and has it said in
/// two steps on the one after, then answers with `fine`.
fn asking(
    listener: TcpListener,
    request: &'static str,
    fine: &'static [u8],
    then: impl FnOnce(&mut TcpStream) + Send + 'static,
) -> JoinHandle<TcpListener> {
    thread::spawn(move || {
        let mut first = listener.accept().unwrap().0;
        let head = head_of(&mut first);
        assert!(head.starts_with(request), "{head}");
        assert!(!head.contains("Proxy-Authorization"), "{head}");
        first.write_all(ASKS).unwrap();
        drop(first);
        let mut stream = listener.accept().unwrap().0;
        let head = head_of(&mut stream);
        let first = format!("Proxy-Authorization: NTLM {}\r\n", encode(b"first"));
        assert!(head.contains(&first), "{head}");
        assert!(!head.contains("Connection: close"), "{head}");
        stream.write_all(challenge().as_bytes()).unwrap();
        let head = head_of(&mut stream);
        assert!(head.starts_with(request), "{head}");
        let answer = format!("Proxy-Authorization: NTLM {}\r\n", encode(b"answer"));
        assert!(head.contains(&answer), "{head}");
        stream.write_all(fine).unwrap();
        then(&mut stream);
        listener
    })
}

/// A proxy at a port that no other test gets, also after this one ends: this process
/// remembers proxies that asked for the user's sign-in by their address and port.
fn listening() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // Held until the process ends, so that the host does not give the port again.
    std::mem::forget(listener.try_clone().unwrap());
    let address = listener.local_addr().unwrap();
    (listener, address)
}

#[test]
fn fr28_a_proxy_that_asks_for_the_users_sign_in_is_given_it() {
    let (listener, proxy) = listening();
    let fine = b"HTTP/1.1 200 Fine\r\n\r\n";
    let answered = asking(listener, "CONNECT far.test:443 ", fine, |it| {
        let mut said = [0; 4];
        it.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"word");
    });
    // The tokens are made by another process, as for a program in a container.
    let (maker, at) = listening();
    let made = thread::spawn(move || serve(&mut maker.accept().unwrap().0, &Twice).unwrap());
    let signer = Remote(move || TcpStream::connect(at));
    let head = b"CONNECT far.test:443 HTTP/1.1\r\nHost: far.test:443\r\n\r\n";
    let reached = reach_signed(head, |_| vec![http(proxy)], &signer);
    assert_eq!(reached.told, fine);
    reached.stream.unwrap().write_all(b"word").unwrap();
    answered.join().unwrap();
    made.join().unwrap();
}

#[test]
fn fr28_what_a_program_sends_after_its_head_goes_once_the_proxy_has_the_users_sign_in() {
    let (listener, proxy) = listening();
    let fine = b"HTTP/1.1 200 Fine\r\n\r\n";
    let answered = asking(listener, "GET http://far.test/ ", fine, |_| {});
    let reached = reach_signed(
        b"GET http://far.test/ HTTP/1.1\r\nHost: far.test\r\n\r\n",
        |_| vec![http(proxy)],
        &Twice,
    );
    assert_eq!(reached.told, fine);
    let listener = answered.join().unwrap();

    // The proxy is known to ask now, so a request with something after its head is not sent
    // before it has the sign-in: one for the same without it stands in for the first step.
    let answered = thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        let head = head_of(&mut stream);
        assert!(head.starts_with("HEAD http://far.test/ "), "{head}");
        assert!(!head.contains("Content-Length"), "{head}");
        let first = format!("Proxy-Authorization: NTLM {}\r\n", encode(b"first"));
        assert!(head.contains(&first), "{head}");
        // An answer to HEAD has nothing after its head, whatever it says.
        let challenge = challenge().replace("Length: 0", "Length: 9");
        stream.write_all(challenge.as_bytes()).unwrap();
        let head = head_of(&mut stream);
        assert!(head.starts_with("POST http://far.test/ "), "{head}");
        assert!(head.contains("Content-Length: 4\r\n"), "{head}");
        let answer = format!("Proxy-Authorization: NTLM {}\r\n", encode(b"answer"));
        assert!(head.contains(&answer), "{head}");
        let mut body = [0; 4];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"body");
        stream.write_all(b"HTTP/1.1 201 Made\r\n\r\n").unwrap();
    });
    let reached = reach_signed(
        b"POST http://far.test/ HTTP/1.1\r\nHost: far.test\r\nContent-Length: 4\r\n\r\n",
        |_| vec![http(proxy)],
        &Twice,
    );
    assert!(reached.told.is_empty());
    let mut stream = reached.stream.unwrap();
    stream.write_all(b"body").unwrap();
    assert_eq!(rest_of(stream), "HTTP/1.1 201 Made\r\n\r\n");
    answered.join().unwrap();
}

#[test]
fn fr28_a_token_is_written_as_a_header_has_it() {
    for (bytes, text) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"\xff\xfe\x00", "//4A"),
    ] {
        assert_eq!(encode(bytes), text);
        assert_eq!(decode(text).unwrap(), bytes);
    }
    assert_eq!(decode("not base64!"), None);
}

#[test]
fn fr28_a_proxy_that_refuses_the_users_sign_in_says_so_itself_to_the_program() {
    let (listener, proxy) = listening();
    let fine = b"HTTP/1.1 200 Fine\r\n\r\n";
    let answered = asking(listener, "GET http://far.test/ ", fine, |_| {});
    let get = b"GET http://far.test/ HTTP/1.1\r\nHost: far.test\r\n\r\n";
    reach_signed(get, |_| vec![http(proxy)], &Twice);
    let listener = answered.join().unwrap();

    // It refuses the first step, which a request without a body stood in for.
    let answered = thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        let head = head_of(&mut stream);
        assert!(head.starts_with("HEAD http://far.test/ "), "{head}");
        stream
            .write_all(
                b"HTTP/1.1 407 Not you\r\nProxy-Authenticate: Basic realm=\"x\"\r\n\
                Content-Length: 12\r\nVia: it\r\n\r\n",
            )
            .unwrap();
    });
    let reached = reach_signed(
        b"POST http://far.test/ HTTP/1.1\r\nHost: far.test\r\nContent-Length: 4\r\n\r\n",
        |_| vec![http(proxy)],
        &Twice,
    );
    answered.join().unwrap();
    // The proxy's own answer, with no body to wait for, and the end of the connection.
    assert_eq!(
        String::from_utf8(reached.told).unwrap(),
        "HTTP/1.1 407 Not you\r\nProxy-Authenticate: Basic realm=\"x\"\r\nVia: it\r\n\
        Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    assert!(reached.stream.is_none());
}

#[test]
fn fr28_a_way_never_leads_to_an_address_the_guest_is_kept_from() {
    let here = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = here.local_addr().unwrap().port();
    here.set_nonblocking(true).unwrap();
    let head = b"CONNECT example.test:443 HTTP/1.1\r\n\r\n";
    // A proxy of the host's own is one of its services too, whichever way it is spoken to.
    for way in [
        Way::Http("127.0.0.1".into(), port),
        Way::Socks("127.0.0.1".into(), port),
    ] {
        let reached = reach_guarded(head, |_| vec![way], &dsx_proxy::sign::Nobody, &|to| {
            to.port() == port
        });
        assert!(reached.stream.is_none());
        assert!(reached.told.starts_with(b"HTTP/1.1 403 "));
    }
    // Nobody ever came.
    let came = here.accept().map(|_| ()).unwrap_err();
    assert_eq!(came.kind(), std::io::ErrorKind::WouldBlock);
}
