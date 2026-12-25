# xmip-core-transport-smtp

SMTP transport: the Simple Mail Transfer Protocol, one mail body one Stream, the envelope addressing. A Receive Location is a mail server clients hand messages to; a Send Location hands each Message to a relay as one mail transaction. A technology of [xmip-core-transport](https://github.com/xmip-io/xmip-core-transport).

## Mail lines and exact Streams

Standard `DATA` preserves the final CRLF. Sending completes an unfinished
last line once. An empty Stream has no data lines. A dot at the start of
a line is doubled on the wire.

An Xmip relay advertises `X-XMIP-OCTETS` in its `EHLO` reply. Only when
offered, the sending Location selects that command in place of `DATA`.
The octet block adds a separate CRLF before the dot line and removes it
on receipt. Arbitrary Stream bytes survive, including a missing final
line ending. A standard client can still choose `DATA` on the same relay.

## Receiving

A Receive Location keeps its listener, bound as its transport is opened (`Configured::listening`), so a client that connects between two receives is queued and taken by the next. It keeps each client's connection too (`transport::serving::Serving`), so a client that sends several messages in one session has each taken by a receive. An arrival names its peer's address and the reverse-path the envelope's `MAIL FROM` gave, for the identity gates (`context::property`). Each command line is read by `net::read::line` in [xmip-core-library-net](https://github.com/xmip-io/xmip-core-library-net), under its ceiling and refused where it is not UTF-8.

## Sending

A Send Location sends to the mailbox its `to` names, through the relay its address names, port 25 where it names none: its own target is the empty one (`transport::destination::OWN`), and a target naming another mailbox, `mailto:orders@example.com`, still wins. It keeps its session with the relay (`transport::Pool`, `client::Session`): greeted and `EHLO` once, then one mail transaction a message. A transaction whose `DATA` was answered, whatever the answer, is followed straight by the next `MAIL FROM` (RFC 5321 section 3.3); one refused before its end is reset with `RSET` (section 4.1.1.5), so the session carries the next; the session says `QUIT` when it is let go. A refusal the relay answers fails the send, retryable on a `4xx` reply and permanent on a `5xx`, and keeps the session. A reply's code is read by `net::reply`.

The `DATA` block is dot-stuffed as the Message is read from the Ledger (`Sending::Streamed`): the capability's `transport::stuffed::Stuffing` doubles a period that opens a line a piece at a time, carries a line that straddles two pieces across them, and writes the terminator once the Message ends, so a send holds a piece of the Message, never all of it (ADR-0018, amendment 2026-12-02). A Message that could not be read whole cuts its session off before the terminator, so the relay keeps nothing of the transaction (RFC 5321 section 3.8) and no `QUIT` is read as part of it. `tests/bounded.rs` relays a little over 16 MiB of lines each opening with a period, straddling every piece, to a relay that digests the block as it comes, the process holding under a mebibyte meanwhile.

## Acknowledgement

A message is taken only after the runtime's whole receive cycle. The client waits for the reply to the end of its `DATA`, and its connection takes no next command meanwhile (`receiving::reply`):

- `Accepted` answers `250`.
- `Refused` answers a permanent reply the client does not retry, among those RFC 5321 section 4.3.2 allows after `DATA`: `550 5.7.1` (RFC 3463, delivery not authorized) for a sender not identified or not permitted, `554 5.6.0` for content refused.
- `Failed` answers `451`, a temporary failure (RFC 5321 section 4.2.5), so the client keeps the message and sends it again.

A message dropped without a verdict shuts the connection unanswered (`transport::answer::Answer`), which a client also retries. `DATA` is read whole and dot-unstuffed by `transport::stuffed`, so a received body is whole in memory, at most `net::MAX_BODY`.

## Security

- **The wire.** In the clear, both ways: a Receive Location listens over the Transmission Control Protocol (TCP) with no Transport Layer Security (TLS) and answers `STARTTLS` `502`, and a Send Location speaks to its relay in the clear.
- **What it presents.** Nothing: a send says `EHLO xmip` and no `AUTH`, and an SMTP Location naming a `secret` is refused as its node starts. On receive, the envelope's `MAIL FROM` is a passed identity for the identification gate, never a proven one (ADR-0019).
- **Not spoken yet** (open problem 278): `STARTTLS` (RFC 3207) both ways, and `AUTH` (RFC 4954).

## The declaration

`src/declaration.rs` declares `from`, `to` and `timeout` and the scheme `smtp`, which `Configured` reads; the crate builds with its `declaration` feature alone, as the capability's guide says: [The declaration](https://github.com/xmip-io/xmip-core-transport/blob/main/doc/adding-a-transport.md#the-declaration). A Location with a `from` is a Send Location, one without a Receive Location.

| setting | side | default | what it sets |
| --- | --- | --- | --- |
| `from` | send | required | the sender's mailbox, said in `MAIL FROM` |
| `to` | send | required | the recipient's mailbox where a target names none |
| `timeout` | both | optional | the wait for a connection, and on one that stalls |

## Verification

The included workflow is manual-only and calls the versioned shared workflow at
`xmip-io/.github@v1`.
