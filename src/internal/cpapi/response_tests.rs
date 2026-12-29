//! Exercise the real HTTP reader including broken framing and missing length headers.
use super::*;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type Test = Result<(), Box<dyn std::error::Error>>;

async fn exchange(
    reply: &'static [u8],
    write: bool,
) -> Result<Result<Value, GatewayError>, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = Url::parse(&format!("http://{}", listener.local_addr()?))?;
    let client = ClientPortalClient::with_limits(base, true, StdDuration::from_secs(3), 4)?;
    let server = async {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = [0; 1024];
        let n = stream.read(&mut buf).await?;
        assert!(n > 0);
        stream.write_all(reply).await?;
        stream.shutdown().await
    };
    let request = async {
        if write {
            client.delete_json(&["orders", "1"]).await
        } else {
            client.get_json(&["accounts"], &[]).await
        }
    };
    let (sent, received) = tokio::join!(server, request);
    sent?;
    Ok(received)
}

#[tokio::test]
async fn unsolicited_partial_json_must_never_count_as_a_receipt_or_complete_snapshot() -> Test {
    for write in [false, true] {
        let res = exchange(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/80\r\nContent-Length: 2\r\n\r\n{}",write).await?;
        assert!(matches!(res,Err(e) if e.code==ErrorCode::BrokerResponseInvalid));
        let res = exchange(
            b"HTTP/1.1 200 OK\r\nContent-Range: bytes 0-1/80\r\nContent-Length: 2\r\n\r\n{}",
            write,
        )
        .await?;
        assert!(matches!(res,Err(e) if e.code==ErrorCode::BrokerResponseInvalid));
    }
    Ok(())
}

#[tokio::test]
async fn body_budget_applies_to_declared_and_chunked_lengths_and_transport_loss_stays_ambiguous()
-> Test {
    let exact = exchange(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue", false).await??;
    assert_eq!(exact, true);
    for reply in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nfalse"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nfa\r\n3\r\nlse\r\n0\r\n\r\n"[..],
    ] {
        let error = exchange(reply, false)
            .await?
            .err()
            .ok_or("oversized JSON accepted")?;
        assert_eq!(error.code, ErrorCode::BrokerResponseInvalid);
        assert!(error.message.contains("size limit"));
    }
    for reply in [
        b"".as_slice(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntr".as_slice(),
    ] {
        let error = exchange(reply, true)
            .await?
            .err()
            .ok_or("truncated receipt")?;
        assert_eq!(error.code, ErrorCode::BrokerBackendUnavailable);
        assert!(!format!("{error:?}").contains("127.0.0.1"));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn quote_deadline_covers_work_between_http_calls() -> Test {
    let client = ClientPortalClient::new(Url::parse("http://127.0.0.1")?, true)?;
    let result = client
        .snapshot_with_deadline::<()>(std::future::pending())
        .await;
    assert!(
        matches!(result,Err(error) if error.code==ErrorCode::BrokerBackendUnavailable && error.retryable)
    );
    Ok(())
}
