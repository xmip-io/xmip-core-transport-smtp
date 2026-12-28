//! Saying and hearing one line at a time.
//!
//! The two mistakes this exists to stop happening twice: reading a multi-line
//! reply as one line, and getting the retryable/permanent judgment backwards.

use std::io::{BufRead, Write};

use net::{MAX_BODY, read, reply};
use transport::error::{Result, TransportError, classify, protocol_error};
use transport::one_line::one_line;

/// Write one command or reply, terminated as the protocol requires, in one
/// write: on a socket with Nagle's algorithm off, one segment, not the line
/// and its ending apart.
///
/// # Errors
///
/// Where `line` holds a line end or a NUL, and nothing is written, or the
/// connection could not be written to.
pub fn say(stream: &mut impl Write, line: &str) -> Result<()> {
    one_line(line.as_bytes(), "an smtp line")?;
    let mut said = String::with_capacity(line.len().saturating_add(2));
    said.push_str(line);
    said.push_str("\r\n");
    stream
        .write_all(said.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| classify("writing a line", &e))
}

/// Read one reply, following continuation lines.
///
/// A multi-line reply is `250-first` … `250 last`. **It is the space in the
/// fourth column that ends it, not the line ending** — reading line-at-a-time
/// and stopping at the first newline is the classic way to hang an SMTP client
/// forever.
///
/// # Errors
///
/// Where the connection closed mid-reply, or a line carried no reply code
/// (`net::reply::code`).
pub fn read_reply(reader: &mut impl BufRead) -> Result<(u16, String)> {
    let mut text = String::new();

    loop {
        let line = read::line(reader)?
            .ok_or_else(|| protocol_error("a connection that closed mid-reply"))?;
        let (code, continued) = reply::code(&line)?;

        text.push_str(&line);

        if !continued {
            return Ok((code, text));
        }

        text.push('\n');
    }
}

/// Read one reply and insist on a particular code.
///
/// # Errors
///
/// Where the server answered anything else. **SMTP runs the opposite way round
/// from HTTP**: 4xx is the transient failure and 5xx is the permanent one.
pub fn expect(reader: &mut impl BufRead, wanted: u16, step: &str) -> Result<()> {
    expect_text(reader, wanted, step).map(drop)
}

/// Read one reply and judge it: `Ok(Ok(()))` where the server answered
/// `wanted`, `Ok(Err(refusal))` where it answered anything else — the
/// session goes on, its transaction reset — and `Err` only where no reply
/// could be read, the session broken.
///
/// # Errors
///
/// Where the connection closed mid-reply, or a line carried no reply code.
pub fn judged(reader: &mut impl BufRead, wanted: u16, step: &str) -> Result<Result<()>> {
    Ok(reply_text(reader, wanted, step)?.map(drop))
}

pub(crate) fn expect_text(reader: &mut impl BufRead, wanted: u16, step: &str) -> Result<String> {
    reply_text(reader, wanted, step)?
}

fn reply_text(reader: &mut impl BufRead, wanted: u16, step: &str) -> Result<Result<String>> {
    let (code, text) = read_reply(reader)?;

    if code == wanted {
        return Ok(Ok(text));
    }

    Ok(Err(TransportError {
        message: format!("{step}: the server answered {text}"),
        retryable: (400..500).contains(&code),
    }))
}

/// Read a DATA payload: the dot-stuffed block up to its terminator, bytes as
/// the sender wrote them (`transport::stuffed`, since 2026-09-10).
///
/// # Errors
///
/// Where the connection closed inside DATA, or the message exceeded
/// [`MAX_BODY`].
pub fn read_data(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    transport::stuffed::read_stuffed(reader, MAX_BODY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn a_multi_line_reply_ends_at_the_space_not_the_newline() {
        let mut reader = &b"250-xmip\r\n250-8BITMIME\r\n250 SIZE\r\n"[..];
        let (code, text) = read_reply(&mut reader).expect("read");

        assert_eq!(code, 250);
        assert_eq!(text, "250-xmip\n250-8BITMIME\n250 SIZE");
        assert!(reader.is_empty(), "the whole reply was consumed");
    }

    #[test]
    fn a_command_carrying_another_is_refused_and_nothing_is_written() {
        let mut written = Vec::new();
        let from = "MAIL FROM:<a@b>\r\nRCPT TO:<c@d>";
        let refused = say(&mut written, from).expect_err("two commands");
        assert!(!refused.retryable);
        assert_eq!(written, b"");
    }

    #[test]
    fn a_single_line_reply_is_one_line() {
        let (code, text) = read_reply(&mut &b"220 xmip ESMTP\r\n"[..]).expect("read");

        assert_eq!(code, 220);
        assert_eq!(text, "220 xmip ESMTP");
    }

    #[test]
    fn a_connection_that_closes_mid_reply_is_a_protocol_error() {
        assert_matches!(read_reply(&mut &b""[..]), Err(_));
    }

    #[test]
    fn four_hundred_is_transient_and_five_hundred_is_not() {
        // Backwards from HTTP, and getting it the HTTP way round means retrying
        // a permanent rejection until retention expires.
        let transient = expect(&mut &b"451 try later\r\n"[..], 250, "MAIL FROM").expect_err("451");
        let permanent =
            expect(&mut &b"550 no such mailbox\r\n"[..], 250, "RCPT TO").expect_err("550");

        assert!(transient.retryable);
        assert!(!permanent.retryable);
    }

    #[test]
    fn data_ends_at_a_lone_period() {
        let data = read_data(&mut &b"one\r\ntwo\r\n.\r\n"[..]).expect("read");

        assert_eq!(data, b"one\r\ntwo\r\n");
    }
}
