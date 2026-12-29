//! A refusal given before the request's body is read (#2546). A server that answers and closes
//! while bytes of the body are unread makes the system reset the connection, and a client that is
//! still writing, or a Mac, loses the answer with it. So the rest of the body is read and dropped
//! first, within a limit of bytes and of time: a caller nobody knows must not hold the hub.

use std::time::Duration;

use axum::extract::Request;
use axum::http::header;
use axum::response::Response;
use futures_util::StreamExt;

/// The largest body a route takes (`files::MAX_FILE_BYTES`).
const MOST_BYTES: usize = crate::files::MAX_FILE_BYTES;

/// For the whole body, counted from the refusal. Longer in tests: on a loaded runner 8 MB may
/// take over 1 s, and the drain cut short is the reset they forbid.
const MOST_TIME: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 1 });

/// `answer`, once the body of `req` is out of the way.
pub(super) async fn refuse(req: Request, answer: Response) -> Response {
    drop_body(req, MOST_BYTES, MOST_TIME).await;
    answer
}

/// Reads the body of `req` and keeps nothing, unless it is declared longer than `bytes` or waits
/// for a `100 Continue`: then none of it is read. What is left unread closes the connection.
async fn drop_body(req: Request, bytes: usize, time: Duration) {
    let headers = req.headers();
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    if headers.contains_key(header::EXPECT) || declared.is_some_and(|n| n > bytes) {
        return;
    }
    let mut pieces = req.into_body().into_data_stream();
    let read = async {
        let mut left = bytes;
        // A body that breaks off has ended too.
        while let Some(Ok(piece)) = pieces.next().await {
            let Some(less) = left.checked_sub(piece.len()) else {
                break;
            };
            left = less;
        }
    };
    let _ = tokio::time::timeout(time, read).await;
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, Bytes};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::Instant;

    use super::*;
    use crate::hub::{Hub, router};
    use crate::store::Store;

    /// A served hub whose token is `tok`: its address.
    async fn served() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let app = router(Hub::new(Store::memory().unwrap()).unwrap(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn head(token: &str, more: &str) -> String {
        format!(
            "POST /events HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer {token}\r\n{more}\r\n\r\n"
        )
    }

    /// Reads one refusal of the token, whole.
    async fn refusal(from: &mut (impl AsyncReadExt + Unpin)) -> String {
        let mut said = Vec::new();
        let read = async {
            let mut some = [0; 1024];
            while !said.ends_with(b"bearer token\"}") {
                let n = from
                    .read(&mut some)
                    .await
                    .expect("the refusal, not a reset");
                assert!(n > 0, "closed after {:?}", String::from_utf8_lossy(&said));
                said.extend_from_slice(&some[..n]);
            }
        };
        tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .expect("no answer");
        let said = String::from_utf8(said).unwrap();
        assert!(said.starts_with("HTTP/1.1 401 "), "{said}");
        said
    }

    /// The client that lost it: before the mend some 19 goes of 20 end in a broken pipe.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_client_still_writing_a_large_body_reads_the_refusal() {
        let url = format!("http://{}/events", served().await);
        let http = reqwest::Client::new();
        let body = Bytes::from(vec![b'x'; 8_000_000]);
        for go in 0..20 {
            let sent = http.post(&url).bearer_auth("wrong").body(body.clone());
            let got = sent
                .send()
                .await
                .unwrap_or_else(|e| panic!("go {go}: {e:?}"));
            assert_eq!(got.status(), 401, "go {go}");
        }
    }

    /// Head, then body: the body is read, so the connection takes the next request.
    #[tokio::test]
    async fn a_body_that_follows_its_head_is_read_before_the_refusal() {
        let addr = served().await;
        for _ in 0..5 {
            let mut c = TcpStream::connect(&addr).await.unwrap();
            let first = head("wrong", "Content-Length: 4");
            c.write_all(first.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            c.write_all(b"body").await.unwrap();
            refusal(&mut c).await;
            let next = head("wrong", "Content-Length: 0");
            c.write_all(next.as_bytes()).await.unwrap();
            refusal(&mut c).await;
        }
    }

    /// Returns although the body never comes, and the limit of time is out of reach.
    async fn not_read(header: header::HeaderName, value: String) {
        let never = futures_util::stream::pending::<std::io::Result<Vec<u8>>>();
        let req = Request::builder().header(header, value);
        let req = req.body(Body::from_stream(never)).unwrap();
        let done = drop_body(req, MOST_BYTES, Duration::from_secs(600));
        tokio::time::timeout(Duration::from_secs(20), done)
            .await
            .expect("not waited for");
    }

    #[tokio::test]
    async fn a_declared_length_over_the_limit_is_not_waited_for() {
        not_read(header::CONTENT_LENGTH, (MOST_BYTES + 1).to_string()).await;
    }

    /// Such a caller has sent no body, and is not asked for it.
    #[tokio::test]
    async fn a_caller_that_expects_continue_is_not_asked_for_its_body() {
        not_read(header::EXPECT, "100-continue".into()).await;
    }

    #[tokio::test]
    async fn a_body_without_end_is_dropped_up_to_the_limit_of_bytes() {
        let endless = futures_util::stream::repeat_with(|| Ok::<_, std::io::Error>(vec![0; 100]));
        let req = Request::new(Body::from_stream(endless));
        let done = drop_body(req, 1000, Duration::from_secs(600));
        tokio::time::timeout(Duration::from_secs(20), done)
            .await
            .expect("the limit of bytes");
    }

    /// One byte each 200 ms: the limit of time is for the whole body, not for each piece.
    #[tokio::test]
    async fn a_slow_body_holds_neither_its_refusal_nor_the_others() {
        let addr = served().await;
        let slow = TcpStream::connect(&addr).await.unwrap();
        let (mut from, mut to) = slow.into_split();
        let began = Instant::now();
        let chunked = head("wrong", "Transfer-Encoding: chunked");
        to.write_all(chunked.as_bytes()).await.unwrap();
        let writer = tokio::spawn(async move {
            while to.write_all(b"1\r\nx\r\n").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
        let other = reqwest::get(format!("http://{addr}/")).await.unwrap();
        assert_eq!(other.status(), 200);
        assert!(began.elapsed() < MOST_TIME, "another one waited");
        refusal(&mut from).await;
        assert!(began.elapsed() >= MOST_TIME, "{:?}", began.elapsed());
        writer.abort();
    }

    #[tokio::test]
    async fn a_hundred_slow_refusals_do_not_hold_up_a_good_request() {
        let addr = served().await;
        let chunked = head("wrong", "Transfer-Encoding: chunked") + "1\r\nx\r\n";
        let mut slow = Vec::new();
        for _ in 0..100 {
            let mut c = TcpStream::connect(&addr).await.unwrap();
            c.write_all(chunked.as_bytes()).await.unwrap();
            slow.push(c);
        }
        let began = Instant::now();
        let good = reqwest::Client::new()
            .get(format!("http://{addr}/state"))
            .bearer_auth("tok");
        assert_eq!(good.send().await.unwrap().status(), 200);
        assert!(began.elapsed() < MOST_TIME, "{:?}", began.elapsed());
        for c in &mut slow {
            refusal(c).await;
        }
    }

    #[tokio::test]
    async fn a_body_that_breaks_off_is_answered_as_one_that_ended() {
        let mut c = TcpStream::connect(served().await).await.unwrap();
        let part = head("wrong", "Content-Length: 100") + "part";
        c.write_all(part.as_bytes()).await.unwrap();
        c.shutdown().await.unwrap();
        refusal(&mut c).await;
    }
}
