use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use untraceable::capture::{CaptureRegion, InMemoryFrame};
use untraceable::inference::gemma4::{discover_local_gemma4, LocalModelSource, DEFAULT_GEMMA4_MODEL_ID};
use untraceable::inference::{
    validate_endpoint_loopback, InferenceConfig, InferenceError, LocalInferenceClient,
    ProviderKind, StreamEvent,
};
use untraceable::overlay::{IslandState, MonitorRect, COMPACT_LOGICAL_WIDTH};
use untraceable::telemetry_lab::{assert_zero_external_sockets, sample_memory};

#[tokio::test]
async fn local_inference_streams_with_zero_external_sockets() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let sse_body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Zero \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"leaks\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let cfg = InferenceConfig {
        endpoint: format!("http://{addr}"),
        provider_kind: ProviderKind::OpenAiCompatible,
        local_only: true,
        ..Default::default()
    };
    let client = LocalInferenceClient::new().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();

    let answer = client.stream_completion(&cfg, "verify local", tx).await.unwrap();
    assert_eq!(answer, "Zero leaks");

    // Verify telemetry_lab confirms zero external sockets during/after loopback inference.
    let audit = assert_zero_external_sockets().unwrap();
    assert!(audit.passed);
    assert!(audit.external_sockets.is_empty());

    let mem = sample_memory().unwrap();
    assert_eq!(mem.pid, std::process::id());

    let mut token_count = 0usize;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, StreamEvent::Token(_)) {
            token_count += 1;
        }
    }
    assert_eq!(token_count, 2);
}

#[test]
fn local_only_blocks_external_hosts() {
    let err = validate_endpoint_loopback("https://api.anthropic.com/v1/messages", true)
        .expect_err("external endpoint must be blocked in local_only mode");
    assert!(matches!(err, InferenceError::NonLoopbackBlocked(_)));
}

#[test]
fn embedded_gemma4_is_default_and_blocks_uncached_download_when_local_only() {
    let cfg = InferenceConfig::default();
    assert_eq!(cfg.provider_kind, ProviderKind::EmbeddedGemma4);
    assert_eq!(cfg.model, DEFAULT_GEMMA4_MODEL_ID);
    assert!(cfg.local_only);

    let source = discover_local_gemma4("nonexistent/gemma-4-test-id");
    assert_eq!(source, LocalModelSource::NotCached);
}

#[test]
fn in_memory_frame_and_island_multi_monitor_geometry() {
    let region = CaptureRegion {
        x: 10,
        y: 20,
        width: 4,
        height: 4,
    };
    let frame = InMemoryFrame::from_bgra(region, vec![0xFF; 64]).unwrap();
    assert_eq!(frame.byte_len(), 64);
    drop(frame);

    let monitors = vec![
        MonitorRect {
            id: "MON1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            is_primary: true,
        },
        MonitorRect {
            id: "MON2".into(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            is_primary: false,
        },
    ];

    let mut state = IslandState::default();
    state.record_position(&monitors, -1200, 120, COMPACT_LOGICAL_WIDTH as i32, 44);
    assert_eq!(state.current_monitor_id.as_deref(), Some("MON2"));

    // Triple-click home snaps back to primary top-center regardless of secondary drag.
    let (hx, hy) = state.compute_home_position(&monitors[0]);
    assert_eq!(hx, (1920 - 260) / 2);
    assert_eq!(hy, 10);
}
