//! Relaying messages through one server, one step at a time, on a session
//! kept between them.
//!
//! A session is greeted and said `EHLO` once, when it opens, and each
//! message after is one mail transaction on it: `MAIL FROM`, `RCPT TO`,
//! `DATA`. A transaction that ended — the end of its `DATA` answered,
//! whatever the answer — is followed straight by the next `MAIL FROM`, as
//! RFC 5321 section 3.3 allows; one refused before its end is reset by
//! `RSET` (section 4.1.1.5), so the session carries the next. The session
//! says `QUIT` when it is let go. Until 2026-10-21 every message connected,
//! greeted, said `EHLO` and `QUIT` of its own.
//!
//! The message's `DATA` is dot-stuffed as the Message is read, a piece at
//! a time, never gathered (open problem 38, 2026-12-02); one whose Message
//! could not be read whole is cut off with its connection before its
//! terminator, so the relay keeps nothing of it.

use std::io::{BufReader, BufWriter, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use transport::error::{Result, classify, protocol_error};
use transport::one_line::one_line;
use transport::pool::quiet;
use transport::socket;
use transport::stuffed::{Framing, OCTETS, Stuffing};
use transport::{Outgoing, Pooled};

use super::session::{expect, judged, say};

/// One mailbox to deliver to.
///
/// Its own type so that "is this even a mailbox" is answered once, before a
/// connection is opened, rather than by the relay after a round trip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recipient(String);

impl Recipient {
    /// # Errors
    ///
    /// Where the target is not a mailbox. `mailto:` is optional; an `@` is
    /// not, and a line end would start a command of its own.
    pub fn parse(target: &str) -> Result<Self> {
        let mailbox = target.trim_prefix("mailto:");

        if !mailbox.contains('@') {
            return Err(protocol_error(format!(
                "an smtp target must be a mailbox — got {target}"
            )));
        }

        one_line(mailbox.as_bytes(), "an smtp mailbox")?;

        Ok(Self(mailbox.to_string()))
    }

    #[must_use]
    pub fn mailbox(&self) -> &str {
        &self.0
    }
}

/// A session with one relay, greeted once and kept between messages.
#[derive(Debug)]
pub struct Session {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    framing: Framing,
    /// Whether the last transaction left the session able to carry the
    /// next: not where its `RSET` failed.
    open: bool,
}

impl Pooled for Session {
    /// A server speaks only when asked, so anything it sent to an idle
    /// session — a `421` before it closes — or its close lets it go.
    fn usable(&mut self) -> bool {
        self.open && self.reader.buffer().is_empty() && quiet(&self.writer)
    }
}

impl Session {
    /// Connect to the relay at `address` within `timeout`, with `timeout`
    /// on every read, and be greeted. `None` waits as long as the operating
    /// system does.
    ///
    /// # Errors
    ///
    /// Where the relay could not be reached within `timeout`, or did not
    /// greet or answer `EHLO`.
    pub fn open(address: &str, timeout: Option<Duration>) -> Result<Self> {
        // The connect is bounded as well as the reads. This was a bare
        // connect until 2026-09-21, which waits on the operating system's
        // schedule, and longer still on a machine out of ephemeral ports.
        let (mut reader, mut writer) = socket::split(socket::connect_tcp(address, timeout)?)?;
        expect(&mut reader, 220, "the greeting")?;
        say(&mut writer, "EHLO xmip")?;
        let reply = super::session::expect_text(&mut reader, 250, "EHLO")?;
        let framing = if reply.lines().skip(1).any(|line| {
            line.strip_prefix("250-")
                .or_else(|| line.strip_prefix("250 "))
                .is_some_and(|keyword| keyword.eq_ignore_ascii_case(OCTETS))
        }) {
            Framing::Octets
        } else {
            Framing::Mail
        };
        Ok(Self {
            reader,
            writer,
            framing,
            open: true,
        })
    }

    /// Relay `outgoing` from `from` to `recipient` as one mail transaction,
    /// its `DATA` written as it is read: `Ok(Ok(()))` where the server took
    /// it, `Ok(Err(refusal))` where it answered a step with a refusal —
    /// retryable on a `4xx`, permanent on a `5xx` — and the session is kept
    /// for the next.
    ///
    /// # Errors
    ///
    /// Where the session broke: the relay closed it or stopped answering,
    /// or the Message could not be read whole, and the session was cut off
    /// before its terminator.
    pub fn deliver(
        &mut self,
        from: &str,
        recipient: &Recipient,
        outgoing: &Outgoing<'_>,
    ) -> Result<Result<()>> {
        let mail = format!("MAIL FROM:<{from}>");
        let rcpt = format!("RCPT TO:<{}>", recipient.mailbox());
        let data = match self.framing {
            Framing::Mail => "DATA",
            Framing::Octets => OCTETS,
        };
        let steps = [
            (mail.as_str(), 250, "MAIL FROM"),
            (rcpt.as_str(), 250, "RCPT TO"),
            (data, 354, data),
        ];
        for (command, wanted, step) in steps {
            say(&mut self.writer, command)?;
            if let Err(refused) = judged(&mut self.reader, wanted, step)? {
                return Ok(Err(self.reset(refused)));
            }
        }
        if let Err(broken) = body(&mut self.writer, outgoing, self.framing) {
            // A DATA that never ends is no message (RFC 5321 section 3.8),
            // and whatever is said after it — a QUIT — would be read as
            // part of it: the session is cut off where it broke.
            drop(self.writer.shutdown(Shutdown::Both));
            self.open = false;
            return Err(broken);
        }
        // The transaction ends here, whatever the answer: the next goes
        // straight on with its `MAIL FROM`.
        judged(&mut self.reader, 250, "the end of data")
    }

    /// `refused`, the transaction it ended reset so the session carries
    /// the next, or let go where the reset is not answered.
    fn reset(&mut self, refused: transport::TransportError) -> transport::TransportError {
        self.open = say(&mut self.writer, "RSET")
            .and_then(|()| expect(&mut self.reader, 250, "RSET"))
            .is_ok();
        refused
    }
}

impl Drop for Session {
    /// Say goodbye, never waiting: the socket stops blocking first, so a
    /// `QUIT` the operating system cannot take at once is not said, and the
    /// reply is not read. Every message the session carried was answered
    /// already, and nothing is left to report; a relay ends a session whose
    /// client is gone on its own.
    fn drop(&mut self) {
        if self.writer.set_nonblocking(true).is_ok() {
            drop(say(&mut self.writer, "QUIT"));
        }
    }
}

/// The message itself as one dot-stuffed block, bytes as they are, the
/// terminator after (`transport::stuffed`, since 2026-09-10), stuffed as
/// the Message is read, a piece at a time (since 2026-12-02).
fn body(stream: &mut impl Write, outgoing: &Outgoing<'_>, framing: Framing) -> Result<()> {
    let mut stuffing = Stuffing::new(BufWriter::new(stream), framing);
    outgoing.write_to(&mut stuffing)?;
    stuffing
        .end()
        .and_then(|mut buffered| buffered.flush())
        .map_err(|e| classify("writing the message data", &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mailto_prefix_is_optional() {
        assert_eq!(
            Recipient::parse("mailto:orders@example.com")
                .expect("parsed")
                .mailbox(),
            "orders@example.com"
        );
        assert_eq!(
            Recipient::parse("orders@example.com")
                .expect("parsed")
                .mailbox(),
            "orders@example.com"
        );
    }

    #[test]
    fn a_target_that_is_not_a_mailbox_is_rejected_before_connecting() {
        // A host and port is a plausible mistake and reaches a relay that
        // rejects it after a round trip. Better to refuse it here.
        let failure = Recipient::parse("127.0.0.1:25").expect_err("not a mailbox");

        assert!(!failure.retryable);

        let smuggled = "a@example.com>\r\nRCPT TO:<b@example.com";
        let failure = Recipient::parse(smuggled).expect_err("two commands");
        assert!(!failure.retryable, "{failure}");
    }

    #[test]
    fn the_body_is_one_block_ended_by_the_terminator() {
        let mut written = Vec::new();
        let message = Outgoing::held(b"Subject: one\r\n\r\nhello");
        body(&mut written, &message, Framing::Mail).expect("written");

        assert_eq!(written, b"Subject: one\r\n\r\nhello\r\n.\r\n");
    }

    #[test]
    fn a_leading_period_is_stuffed_so_it_does_not_end_the_message() {
        let mut written = Vec::new();
        body(
            &mut written,
            &Outgoing::held(b"one\r\n.hidden"),
            Framing::Mail,
        )
        .expect("written");

        assert_eq!(written, b"one\r\n..hidden\r\n.\r\n");
    }

    #[test]
    fn a_line_straddling_two_pieces_and_a_period_opening_a_piece_are_stuffed_as_whole() {
        // Open problem 38, 2026-12-02: the DATA is stuffed as the Message
        // is read, in the pieces a streamed body is written on in
        // (`transport::outgoing`), and the line is carried across them.
        const PIECE: usize = 8 * 1024;
        let cuts: [(usize, &[u8]); 2] = [
            (PIECE - 1, b"\r\n.straddles"),
            (PIECE - 2, b"\r\n.opens the second piece"),
        ];
        for (at, cut) in cuts {
            let mut bytes = vec![b'x'; at];
            bytes.extend_from_slice(cut);
            bytes.extend(vec![b'y'; PIECE]);
            let read = bytes.clone();
            let streamed = Outgoing::new(bytes.len() as u64, move || {
                Ok(Box::new(std::io::Cursor::new(read.clone())))
            });
            let mut written = Vec::new();
            body(&mut written, &streamed, Framing::Mail).expect("written");
            assert!(written[at..].starts_with(b"\r\n.."), "cut at {at}");
            assert!(written == transport::stuffed::stuff(&bytes), "cut at {at}");
        }
    }
}
