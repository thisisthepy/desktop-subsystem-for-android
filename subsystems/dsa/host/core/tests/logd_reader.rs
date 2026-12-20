//! Android's log read straight from logd, over a connection that the guest's kernel carries to
//! logd's reader socket, with logd faked: the connection is a buffer of what logd sends, and
//! the buffer of what the reader sent.

use std::io::{Cursor, Read, Write};

use dsa_host_core::guest_log::{
    read_logd, LogBuffer, LogEntry, LogFilter, DEFAULT_BUFFERS, INFO, WARN,
};
use dsx_kernel::links::{send_message, take_message, Taken};

/// One logd entry as logd sends it: a v4 header, then priority, tag and message.
fn packet(lid: u32, priority: u8, tag: &str, message: &str) -> Vec<u8> {
    let mut payload = vec![priority];
    payload.extend_from_slice(tag.as_bytes());
    payload.push(0);
    payload.extend_from_slice(message.as_bytes());
    payload.push(0);
    let mut out = Vec::new();
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(&28u16.to_le_bytes());
    out.extend_from_slice(&1234i32.to_le_bytes());
    out.extend_from_slice(&1240u32.to_le_bytes());
    out.extend_from_slice(&1_700_000_000u32.to_le_bytes());
    out.extend_from_slice(&500_000_000u32.to_le_bytes());
    out.extend_from_slice(&lid.to_le_bytes());
    out.extend_from_slice(&1000u32.to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// The reader's side of the connection: what logd sends, and what the reader sent.
struct Connection {
    from_logd: Cursor<Vec<u8>>,
    to_logd: Vec<u8>,
}

impl Connection {
    fn new(packets: &[Vec<u8>]) -> Self {
        let mut from_logd = Vec::new();
        for packet in packets {
            send_message(&mut from_logd, packet).unwrap();
        }
        Connection {
            from_logd: Cursor::new(from_logd),
            to_logd: Vec::new(),
        }
    }

    /// The request logd got.
    fn request(&self) -> String {
        let mut message = Vec::new();
        assert_eq!(
            take_message(&mut Cursor::new(&self.to_logd), &mut message, 1024).unwrap(),
            Taken::Message
        );
        String::from_utf8(message).unwrap()
    }
}

impl Read for Connection {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.from_logd.read(buf)
    }
}

impl Write for Connection {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.to_logd.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn read(connection: &mut Connection, filter: &LogFilter, dump: bool) -> Vec<LogEntry> {
    let mut entries = Vec::new();
    read_logd(connection, filter, dump, &mut |entry| {
        entries.push(entry);
        true
    })
    .unwrap();
    entries
}

#[test]
fn fr21_a_reader_asks_logd_itself_for_the_buffers_it_wants() {
    let mut connection = Connection::new(&[]);
    read(&mut connection, &LogFilter::default(), false);
    assert_eq!(connection.request(), "stream lids=0,3,4 tail=1000");
    let mut connection = Connection::new(&[]);
    let filter = LogFilter {
        buffers: 1 << 3,
        tags: Vec::new(),
    };
    read(&mut connection, &filter, true);
    assert_eq!(connection.request(), "dumpAndClose lids=2");
}

#[test]
fn fr21_a_reader_gets_logds_records_as_logd_sends_them() {
    let mut connection = Connection::new(&[
        packet(0, INFO, "ActivityManager", "Start proc 4242"),
        packet(3, WARN, "Zygote", "late"),
    ]);
    let entries = read(&mut connection, &LogFilter::default(), false);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].buffer, LogBuffer::Main);
    assert_eq!(entries[0].tag, "ActivityManager");
    assert_eq!(entries[0].message, "Start proc 4242");
    assert_eq!(entries[0].pid, 1234);
    assert_eq!(entries[0].time_ns, 1_700_000_000_500_000_000);
    assert_eq!(entries[1].buffer, LogBuffer::System);
    assert_eq!(entries[1].priority, WARN);
}

#[test]
fn fr21_a_reader_gets_only_what_its_tags_pick() {
    let mut connection = Connection::new(&[
        packet(0, INFO, "Quiet", "skipped"),
        packet(0, WARN, "Quiet", "kept"),
        packet(0, INFO, "Loud", "kept too"),
    ]);
    let filter = LogFilter {
        buffers: DEFAULT_BUFFERS,
        tags: vec![("Quiet".into(), WARN)],
    };
    let messages: Vec<String> = read(&mut connection, &filter, false)
        .into_iter()
        .map(|entry| entry.message)
        .collect();
    assert_eq!(messages, ["kept", "kept too"]);
}

#[test]
fn fr21_a_reader_that_is_done_stops_reading() {
    let mut connection =
        Connection::new(&[packet(0, INFO, "A", "one"), packet(0, INFO, "A", "two")]);
    let mut count = 0;
    read_logd(&mut connection, &LogFilter::default(), false, &mut |_| {
        count += 1;
        false
    })
    .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn fr21_a_connection_that_breaks_in_a_record_is_an_error() {
    let mut connection = Connection::new(&[packet(0, INFO, "A", "one")]);
    let cut = connection.from_logd.get_ref().len() - 3;
    connection.from_logd.get_mut().truncate(cut);
    let error = read_logd(&mut connection, &LogFilter::default(), false, &mut |_| true);
    assert!(error.is_err());
}

#[test]
fn fr21_records_dropped_for_a_slow_reader_come_as_one_record_in_their_place() {
    let mut connection = Connection::new(&[packet(0, INFO, "A", "before")]);
    // What the guest's kernel sends in place of the records it dropped, then the next one.
    let wire = connection.from_logd.get_mut();
    wire.extend_from_slice(&((1u32 << 31) | 37).to_le_bytes());
    send_message(wire, &packet(0, INFO, "A", "after")).unwrap();
    // A filter that would pass none of them still gets the count.
    let filter = LogFilter {
        buffers: DEFAULT_BUFFERS,
        tags: vec![("*".into(), WARN)],
    };
    let entries = read(&mut connection, &filter, false);
    assert_eq!(entries, [LogEntry::dropped(37)]);
    let entries = read(
        &mut Connection {
            from_logd: Cursor::new(connection.from_logd.into_inner()),
            to_logd: Vec::new(),
        },
        &LogFilter::default(),
        false,
    );
    let messages: Vec<String> = entries.iter().map(LogEntry::threadtime).collect();
    assert_eq!(messages.len(), 3);
    assert!(messages[0].ends_with("before"));
    assert_eq!(messages[1], "--------- 37 records dropped");
    assert!(messages[2].ends_with("after"));
}

#[test]
fn fr21_a_malformed_record_ends_only_the_log_stream() {
    // A record whose payload is longer than what came.
    let mut broken = packet(0, INFO, "A", "broken");
    broken.truncate(broken.len() - 4);
    let mut connection = Connection::new(&[
        packet(0, INFO, "A", "before"),
        broken,
        packet(0, INFO, "A", "after"),
    ]);
    let mut messages = Vec::new();
    let ended = read_logd(
        &mut connection,
        &LogFilter::default(),
        false,
        &mut |entry| {
            messages.push(entry.message);
            true
        },
    );
    // The reader is told why its stream ended, and nothing after the broken record is taken
    // for a record.
    assert!(ended.unwrap_err().contains("not one"));
    assert_eq!(messages, ["before"]);
}
