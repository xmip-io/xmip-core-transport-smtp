//! A Message many times a chunk's size is relayed as one `DATA` block
//! dot-stuffed as it is read, every line opening with a period and lines
//! straddling the pieces it is read in: the relay takes the block a period
//! doubled at each line's start, the terminator after, and what the send
//! held stays a few pieces of it, whatever its length (open problem 38,
//! 2026-12-02; the runtime's byte budget charges a send that streams six
//! chunks, not the Message).
//!
//! One test in a program of its own: the allocator's count is the whole
//! process's, so nothing runs beside it.
#![expect(
    clippy::expect_used,
    reason = "a test program: a step that fails is the test's failure, said where it failed"
)]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use transport::loopback::LOOPBACK_TIMEOUT;
use transport::made::Digested;
use transport::{Configured, Outgoing, Transport};
use xmip_core_transport_smtp::SmtpTransport;

#[global_allocator]
static HELD: xcore::held::Counted = xcore::held::Counted;

/// Every line of the Message: it opens with a period, and its length
/// divides no piece, so lines straddle the pieces the Message is read in
/// and some piece opens with a period.
const LINE: &[u8] = b".a line opening with a period\r\n";

/// The Message: its lines, a little over 16 MiB.
const LENGTH: u64 = LINE.len() as u64 * 541_201;

/// What the send, its session and the relay may hold together, however
/// long the Message: a few pieces and their buffers.
const BOUND: usize = 1024 * 1024;

/// The block's terminator, which nothing stuffed carries before it.
const TERMINATOR: &[u8; 5] = b"\r\n.\r\n";

/// `length` bytes of [`LINE`] after [`LINE`], made as they are read.
struct Lines {
    at: u64,
    length: u64,
}

impl Read for Lines {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.length - self.at).unwrap_or(usize::MAX);
        let taken = out.len().min(left);
        for (slot, at) in out[..taken].iter_mut().zip(self.at..) {
            let within = usize::try_from(at % LINE.len() as u64).unwrap_or_default();
            *slot = LINE[within];
        }
        self.at += taken as u64;
        Ok(taken)
    }
}

/// The block a relay takes of the Message, stuffed by RFC 5321's rule
/// here, apart from the code under test: each line's period doubled, the
/// terminator after.
fn stuffed() -> (u64, [u8; 32]) {
    let mut digested = Digested::default();
    for _ in 0..LENGTH / LINE.len() as u64 {
        digested.write_all(b".").expect("digested");
        digested.write_all(LINE).expect("digested");
    }
    digested.write_all(TERMINATOR).expect("digested");
    digested.finish()
}

/// A relay that greets, answers every command, and digests the `DATA`
/// block as its bytes come, its terminator included, never holding it:
/// what it took.
fn relay(listener: &TcpListener) -> (u64, [u8; 32]) {
    let (stream, _) =
        transport::socket::accept_tcp(listener, Some(LOOPBACK_TIMEOUT)).expect("accept");
    let mut reader = BufReader::new(&stream);
    let mut writer = &stream;
    writer.write_all(b"220 bounded\r\n").expect("greeted");
    let mut taken = None;
    let mut command = String::new();
    loop {
        command.clear();
        if reader.read_line(&mut command).expect("a command") == 0 {
            break;
        }
        if command.starts_with("DATA") {
            writer.write_all(b"354 go on\r\n").expect("answered");
            taken = Some(block(&mut reader));
        }
        let quit = command.starts_with("QUIT");
        let answer: &[u8] = if quit { b"221 bye\r\n" } else { b"250 ok\r\n" };
        writer.write_all(answer).expect("answered");
        if quit {
            break;
        }
    }
    taken.expect("a block")
}

/// The block up to and including its terminator, digested as it comes.
fn block(reader: &mut impl BufRead) -> (u64, [u8; 32]) {
    let mut digested = Digested::default();
    let mut last = [0u8; 5];
    loop {
        let read = reader.fill_buf().expect("the block");
        assert!(!read.is_empty(), "the block ended before its terminator");
        let ended = read.iter().position(|&byte| {
            last.rotate_left(1);
            last[4] = byte;
            &last == TERMINATOR
        });
        let used = ended.map_or(read.len(), |at| at + 1);
        digested.write_all(&read[..used]).expect("digested");
        reader.consume(used);
        if ended.is_some() {
            return digested.finish();
        }
    }
}

#[test]
fn a_message_far_larger_than_a_chunk_is_stuffed_as_it_is_read_in_bounded_memory() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    let far_end = thread::spawn(move || relay(&listener));
    let transport =
        SmtpTransport::sending(address, "xmip@example.com").timing_out_after(LOOPBACK_TIMEOUT);
    assert!(!transport.sending().gathered(), "{:?}", transport.sending());
    let opens = AtomicUsize::new(0);
    let outgoing = Outgoing::new(LENGTH, || {
        opens.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Lines {
            at: 0,
            length: LENGTH,
        }))
    });
    let (held, sent) =
        xcore::held::above(|| transport.send_from("mailto:orders@example.com", outgoing));
    sent.expect("relayed");
    drop(transport);
    let taken = far_end.join().expect("the relay");
    println!("smtp: {LENGTH} bytes relayed, {held} bytes held at most");
    assert_eq!(
        taken,
        stuffed(),
        "every period doubled, the terminator after"
    );
    assert_eq!(opens.load(Ordering::Relaxed), 1, "read once");
    assert!(held < BOUND, "{held} bytes held while {LENGTH} were sent");
}
