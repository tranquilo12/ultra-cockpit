//! Private Unix-domain socket IPC server (`0700` dir, `0600` socket, peer UID verification).
//!
//! Supports dual-mode bounded framing (1 MiB max):
//! - Binary zero-overhead length-prefixed `postcard` frames (`"UC" + u32_le + payload`)
//!   Bounded newline-delimited JSON lines (backward-compatible)
//!
//! Plus persistent push `Subscribe { since_seq }` streams driven directly by `ArcSwap` sequence changes.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tracing::{info, warn};
use ultra_contract::{
    IPC_MAGIC, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse, MAX_IPC_FRAME_BYTES,
    PROTOCOL_VERSION, decode_postcard_payload, encode_postcard_frame,
};

use crate::runtime::{DaemonHandle, SnapshotBundle};

pub async fn serve_unix_ipc(
    socket_path: &Path,
    daemon: DaemonHandle,
    mut shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    // SAFETY: `getuid()` has no preconditions and returns the current process effective/real UID.
    let expected_uid = unsafe { libc::getuid() };
    info!(path = %socket_path.display(), uid = expected_uid, "UDS IPC listening");

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let _ = std::fs::remove_file(socket_path);
                    return Ok(());
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let d = daemon.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_client(stream, expected_uid, d).await {
                                warn!("IPC client error: {e}");
                            }
                        });
                    }
                    Err(e) => warn!("IPC accept error: {e}"),
                }
            }
        }
    }
}

async fn write_json_error<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    idem: &str,
    code: &str,
    msg: &str,
) -> std::io::Result<()> {
    let resp = IpcResponse {
        protocol_version: PROTOCOL_VERSION,
        ok: false,
        idempotency_key: idem.to_string(),
        payload: IpcPayload::Error {
            code: code.to_string(),
            message: msg.to_string(),
        },
    };
    let mut encoded = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await
}

async fn write_snapshot_bundle<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    bundle: &SnapshotBundle,
    is_postcard: bool,
) -> std::io::Result<()> {
    if is_postcard {
        writer.write_all(&bundle.ipc_snapshot_postcard).await?;
    } else {
        let resp = IpcResponse {
            protocol_version: PROTOCOL_VERSION,
            ok: true,
            idempotency_key: String::new(),
            payload: IpcPayload::Snapshot(bundle.snapshot.clone()),
        };
        let mut encoded = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
        encoded.push('\n');
        writer.write_all(encoded.as_bytes()).await?;
    }
    writer.flush().await
}

async fn handle_client(
    stream: UnixStream,
    expected_uid: u32,
    daemon: DaemonHandle,
) -> std::io::Result<()> {
    let cred = stream.peer_cred()?;
    if cred.uid() != expected_uid {
        warn!(
            peer_uid = cred.uid(),
            expected_uid, "rejected IPC peer with mismatched UID"
        );
        return Ok(());
    }

    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::with_capacity(64 * 1024, reader);

    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            break;
        }

        let (envelope, is_postcard) = if buf[0] == IPC_MAGIC[0] {
            let mut hdr = [0u8; 6];
            reader.read_exact(&mut hdr).await?;
            if hdr[0..2] != IPC_MAGIC {
                write_json_error(&mut writer, "", "bad_frame", "invalid binary IPC magic").await?;
                break;
            }
            let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
            if len == 0 || len > MAX_IPC_FRAME_BYTES {
                write_json_error(
                    &mut writer,
                    "",
                    "frame_too_large",
                    "binary IPC frame out of bounds",
                )
                .await?;
                break;
            }
            let mut payload = vec![0u8; len];
            reader.read_exact(&mut payload).await?;
            match decode_postcard_payload::<IpcEnvelope>(&payload) {
                Ok(env) => (env, true),
                Err(e) => {
                    let resp = IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: false,
                        idempotency_key: String::new(),
                        payload: IpcPayload::Error {
                            code: "bad_postcard".into(),
                            message: e,
                        },
                    };
                    if let Ok(frame) = encode_postcard_frame(&resp) {
                        writer.write_all(&frame).await?;
                        writer.flush().await?;
                    }
                    continue;
                }
            }
        } else {
            let mut line = String::new();
            let n = (&mut reader)
                .take(MAX_IPC_FRAME_BYTES as u64)
                .read_line(&mut line)
                .await?;
            if n == 0 {
                break;
            }
            if line.len() >= MAX_IPC_FRAME_BYTES && !line.ends_with('\n') {
                write_json_error(
                    &mut writer,
                    "",
                    "frame_too_large",
                    "JSON line exceeds 1 MiB limit",
                )
                .await?;
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<IpcEnvelope>(&line) {
                Ok(env) => (env, false),
                Err(e) => {
                    write_json_error(&mut writer, "", "bad_json", &e.to_string()).await?;
                    continue;
                }
            }
        };

        if envelope.protocol_version == PROTOCOL_VERSION
            && let IpcRequest::Subscribe { since_seq } = envelope.request
        {
            let mut seq_rx = daemon.subscribe_seq();
            let initial = daemon.latest_snapshot_bundle();
            if initial.snapshot.snapshot_seq > since_seq {
                write_snapshot_bundle(&mut writer, &initial, is_postcard).await?;
            }
            let mut eof_buf = [0u8; 1];
            loop {
                tokio::select! {
                    changed = seq_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let bundle = daemon.latest_snapshot_bundle();
                        write_snapshot_bundle(&mut writer, &bundle, is_postcard).await?;
                    }
                    read_res = reader.read(&mut eof_buf) => {
                        match read_res {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                }
            }
            return Ok(());
        }

        // Fast zero-copy path for binary GetSnapshot.
        if is_postcard
            && envelope.protocol_version == PROTOCOL_VERSION
            && matches!(envelope.request, IpcRequest::GetSnapshot)
        {
            let bundle = daemon.latest_snapshot_bundle();
            writer.write_all(&bundle.ipc_snapshot_postcard).await?;
            writer.flush().await?;
            continue;
        }

        let resp = daemon.dispatch(envelope).await;
        if is_postcard {
            match encode_postcard_frame(&resp) {
                Ok(frame) => {
                    writer.write_all(&frame).await?;
                    writer.flush().await?;
                }
                Err(e) => {
                    let fallback = IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: false,
                        idempotency_key: resp.idempotency_key,
                        payload: IpcPayload::Error {
                            code: "encode_error".into(),
                            message: e,
                        },
                    };
                    if let Ok(frame) = encode_postcard_frame(&fallback) {
                        writer.write_all(&frame).await?;
                        writer.flush().await?;
                    }
                }
            }
        } else {
            let mut encoded = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
            encoded.push('\n');
            writer.write_all(encoded.as_bytes()).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}
