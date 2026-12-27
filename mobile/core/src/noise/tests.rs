//! The phone against what is not its hub: each stand-in answers its own way.

use snow::Builder;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::*;

#[derive(Clone, Copy)]
enum Manner {
    /// Answers message 1 with 48 bytes of its own, as long as a real message 2.
    False2,
    /// Says that a message over `MAX_HANDSHAKE` follows, and sends none of it.
    Long2,
    /// Accepts and says nothing.
    Silent,
    /// Does the handshake, then sends a message 4 that is none.
    False4,
    /// Does the handshake, then sends a real message 4 that is not empty.
    Wordy4,
}

/// What `dial` makes of a stand-in, and what the stand-in got after its last word.
async fn against(manner: Manner) -> (Failure, Vec<u8>) {
    let (hub_private, hub_key) = keypair().unwrap();
    let (private, _) = keypair().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (tell, told) = oneshot::channel();
    tokio::spawn(async move {
        let (mut wire, _) = listener.accept().await.unwrap();
        let mut noise = Builder::new(PATTERN.parse().unwrap())
            .prologue(PROLOGUE)
            .unwrap()
            .local_private_key(&*hub_private)
            .unwrap()
            .build_responder()
            .unwrap();
        let mut clear = [0; MAX_HANDSHAKE];
        let mut out = [0; MAX_HANDSHAKE];
        match manner {
            Manner::Silent => {}
            Manner::False2 => {
                receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                send(&mut wire, &[7; 48]).await.unwrap();
            }
            Manner::Long2 => {
                receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                let length = u16::try_from(MAX_HANDSHAKE + 1).unwrap();
                wire.write_all(&length.to_be_bytes()).await.unwrap();
            }
            Manner::False4 | Manner::Wordy4 => {
                let first = receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                noise.read_message(&first, &mut clear).unwrap();
                let n = noise.write_message(&[], &mut out).unwrap();
                send(&mut wire, &out[..n]).await.unwrap();
                let third = receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                noise.read_message(&third, &mut clear).unwrap();
                let noise = noise.into_stateless_transport_mode().unwrap();
                if matches!(manner, Manner::False4) {
                    send(&mut wire, &[7; 16]).await.unwrap();
                } else {
                    let n = noise.write_message(0, b"x", &mut out).unwrap();
                    send(&mut wire, &out[..n]).await.unwrap();
                }
            }
        }
        let mut after = Vec::new();
        let _ = wire.read_to_end(&mut after).await;
        let _ = tell.send(after);
    });
    let peer = Peer {
        address: &address,
        hub_key: &hub_key,
        private: &private,
    };
    let why = dial(&peer, b"code and name").await.err().expect("refused");
    (why, told.await.unwrap())
}

/// Sooner than `PATIENCE`: the refusal is for what came, not for the wait.
async fn at_once(manner: Manner) -> (Failure, Vec<u8>) {
    let done = tokio::time::timeout(PATIENCE / 2, against(manner)).await;
    done.expect("refused at once")
}

#[tokio::test]
async fn a_false_second_message_gets_nothing_more() {
    let (why, after) = at_once(Manner::False2).await;
    assert_eq!(why, Failure::NotThisHub);
    assert_eq!(after, b"", "the code went to who is not the hub");
}

#[tokio::test]
async fn an_over_long_second_message_is_refused_unread() {
    let (why, after) = at_once(Manner::Long2).await;
    assert_eq!(why, Failure::NotThisHub);
    assert_eq!(after, b"");
}

#[tokio::test]
async fn a_fourth_message_that_is_not_the_hubs_empty_one_admits_nothing() {
    for manner in [Manner::False4, Manner::Wordy4] {
        assert_eq!(at_once(manner).await.0, Failure::NotThisHub);
    }
}

#[tokio::test]
async fn who_says_nothing_is_waited_for_no_longer_than_patience() {
    let started = Instant::now();
    let done = tokio::time::timeout(2 * PATIENCE, against(Manner::Silent)).await;
    assert_eq!(done.expect("gives up").0, Failure::Unreachable);
    assert!(started.elapsed() >= PATIENCE);
}
