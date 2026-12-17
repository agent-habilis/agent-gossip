use std::time::Duration;

use super::http_client::http_client;
use super::parse_notice::parse_notice;
use super::read_capped_body::read_capped_body;
use super::update_check_disabled::update_check_disabled;
use super::update_notice::UpdateNotice;
use super::version_endpoint::version_endpoint;

/// The whole check, from connect to the last byte, may take this long. It runs
/// beside the start of a session, so this is also the most it can ever add.
const CHECK_BUDGET: Duration = Duration::from_millis(1500);

async fn fetch_notice(endpoint: &str, current: &str) -> Option<UpdateNotice> {
    let client = http_client(&format!("agent-gossip/{current}"))?;
    let response = client
        .get(format!("{endpoint}?current={current}"))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let body = read_capped_body(response).await?;
    parse_notice(current, &body)
}

/// Ask agent-gossip.com whether this binary is out of date. It never blocks or
/// fails a join: a disabled check makes no request, and every error, a slow
/// answer included, is `None`.
pub(crate) async fn check_for_update() -> Option<UpdateNotice> {
    if update_check_disabled() {
        return None;
    }
    check_endpoint(&version_endpoint(), env!("CARGO_PKG_VERSION"), CHECK_BUDGET).await
}

async fn check_endpoint(endpoint: &str, current: &str, budget: Duration) -> Option<UpdateNotice> {
    tokio::time::timeout(budget, fetch_notice(endpoint, current))
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const GOOD: &str =
        r#"{"latest":"0.21.0","outdated":true,"url":"https://agent-gossip.com/docs/updating/"}"#;

    async fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback is always bindable");
        let port = listener
            .local_addr()
            .expect("a bound socket has an address")
            .port();
        (listener, port)
    }

    /// One-connection stub: reads the request, writes `reply`, closes. Returns the endpoint and a
    /// handle that yields the request head it saw.
    async fn stub(reply: Vec<u8>) -> (String, tokio::task::JoinHandle<String>) {
        let (listener, port) = listen().await;
        let seen = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("the check connects");
            let mut buffer = vec![0_u8; 4096];
            let read = stream.read(&mut buffer).await.expect("the request arrives");
            let _ = stream.write_all(&reply).await;
            let _ = stream.shutdown().await;
            String::from_utf8_lossy(&buffer[..read]).into_owned()
        });
        (format!("http://127.0.0.1:{port}/api/version"), seen)
    }

    /// Answers one request with a chunked body that never ends.
    async fn serve_endless(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.expect("the check connects");
        let mut buffer = vec![0_u8; 4096];
        let _ = stream.read(&mut buffer).await;
        let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        if stream.write_all(head).await.is_err() {
            return;
        }
        let chunk = format!("400\r\n{}\r\n", "a".repeat(0x400));
        while stream.write_all(chunk.as_bytes()).await.is_ok() {}
    }

    fn ok(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn an_outdated_answer_gives_a_notice_and_the_request_names_the_version() {
        let (endpoint, seen) = stub(ok(GOOD)).await;
        let notice = super::check_endpoint(&endpoint, "0.20.2", Duration::from_secs(5))
            .await
            .expect("a valid answer gives a notice");
        assert!(
            notice.display().contains("0.21.0"),
            "the line names the latest version: {}",
            notice.display()
        );
        let head = seen.await.expect("the stub saw the request");
        assert!(
            head.starts_with("GET /api/version?current=0.20.2 "),
            "{head}"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("user-agent: agent-gossip/0.20.2"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn a_non_200_answer_gives_none() {
        let reply =
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (endpoint, _) = stub(reply.to_vec()).await;
        assert_eq!(
            super::check_endpoint(&endpoint, "0.20.2", Duration::from_secs(5)).await,
            None,
            "only a 200 with a valid body gives a notice"
        );
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (target, _) = stub(ok(GOOD)).await;
        let reply = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (endpoint, _) = stub(reply.into_bytes()).await;
        assert_eq!(
            super::check_endpoint(&endpoint, "0.20.2", Duration::from_secs(5)).await,
            None,
            "only a 200 with a valid body gives a notice"
        );
    }

    #[tokio::test]
    async fn a_declared_length_over_the_cap_gives_none() {
        let padded = format!("{GOOD}{}", " ".repeat(5000));
        let (endpoint, _) = stub(ok(&padded)).await;
        assert_eq!(
            super::check_endpoint(&endpoint, "0.20.2", Duration::from_secs(5)).await,
            None,
            "only a 200 with a valid body gives a notice"
        );
    }

    #[tokio::test]
    async fn an_endless_body_with_no_length_is_cut_at_the_cap() {
        // Chunked and endless: a reader that buffered the body would never return.
        let (listener, port) = listen().await;
        tokio::spawn(serve_endless(listener));
        let started = Instant::now();
        let notice = super::check_endpoint(
            &format!("http://127.0.0.1:{port}/api/version"),
            "0.20.2",
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(notice, None, "an endless body is no answer");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the cap stops the read, not the budget"
        );
    }

    #[tokio::test]
    async fn a_server_that_never_answers_gives_none_within_the_budget() {
        let (listener, port) = listen().await;
        let _held = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.expect("the check connects");
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let started = Instant::now();
        let notice = super::check_endpoint(
            &format!("http://127.0.0.1:{port}/api/version"),
            "0.20.2",
            Duration::from_millis(300),
        )
        .await;
        assert_eq!(notice, None, "no answer inside the budget is no notice");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the budget of 300 ms ends the wait, and it took {:?}",
            started.elapsed()
        );
    }
}
