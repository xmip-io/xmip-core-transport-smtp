//! Independent DATA peer. Neither direction uses the other Xmip endpoint.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

use transport::Outgoing;
use transport::loopback::LOOPBACK_TIMEOUT;
use xmip_core_transport_smtp::client::{Recipient, Session};
use xmip_core_transport_smtp::server;

#[test]
fn standard_data_preserves_the_final_line_and_consumes_only_the_dot_line() {
    let script = b"EHLO other\r\nDATA\r\nSubject: orders\r\n\r\n..hello\r\n.\r\nQUIT\r\n";
    let mut replies = Vec::new();
    let mut reader = script.as_slice();
    let mut next = || server::command(&mut replies, &mut reader).expect("command");
    assert!(matches!(next(), server::Next::Continue));
    let body = match next() {
        server::Next::Data(bytes) => Some(bytes),
        _ => None,
    }
    .expect("DATA");
    assert!(matches!(next(), server::Next::Done));
    assert_eq!(body, b"Subject: orders\r\n\r\n.hello\r\n");
    assert!(replies.ends_with(b"221 closing\r\n"));
}

#[test]
fn standard_relay_gets_one_line_ending_and_no_extra_empty_line() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    let relay = thread::spawn(move || {
        let (mut socket, _) =
            transport::socket::accept_tcp(&listener, Some(LOOPBACK_TIMEOUT)).expect("accept");
        let mut reader = BufReader::new(socket.try_clone().expect("read side"));
        socket.write_all(b"220 relay\r\n").expect("greeting");
        for expected in [
            ".\r\n",
            "..line\r\n.\r\n",
            "..line\r\n.\r\n",
            "a\r\n\r\n.\r\n",
        ] {
            loop {
                let mut command = String::new();
                assert_ne!(reader.read_line(&mut command).expect("command"), 0);
                if command == "DATA\r\n" {
                    break;
                }
                socket.write_all(b"250 ok\r\n").expect("reply");
            }
            socket.write_all(b"354 go\r\n").expect("go");
            let mut data = String::new();
            while !data.ends_with("\r\n.\r\n") && data != ".\r\n" {
                assert_ne!(reader.read_line(&mut data).expect("line"), 0);
            }
            assert_eq!(data, expected);
            socket.write_all(b"250 ok\r\n").expect("taken");
        }
    });
    let mut session = Session::open(&address, Some(LOOPBACK_TIMEOUT)).expect("open");
    let to = Recipient::parse("orders@example.com").expect("mailbox");
    for bytes in [b"".as_slice(), b".line", b".line\r\n", b"a\r\n\r\n"] {
        session
            .deliver("a@example.com", &to, &Outgoing::held(bytes))
            .expect("exchange")
            .expect("accepted");
    }
    relay.join().expect("relay");
}
