//! Private Unix-domain socket IPC server (`0700` dir, `0600` socket, peer UID verification).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tracing::{info, warn};
use ultra_contract::{IpcEnvelope, IpcPayload, IpcResponse, PROTOCOL_VERSION};

use crate::runtime::DaemonHandle;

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

async fn handle_client(
    stream: UnixStream,
    expected_uid: u32,
    daemon: DaemonHandle,
) -> std::io::Result<()> {
    let cred = stream.peer_cred()?;
    if cred.uid() != expected_uid {
        warn!(peer_uid = cred.uid(), expected_uid, "rejected IPC peer with mismatched UID");
        return Ok(());
    }

    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<IpcEnvelope>(&line) {
            Ok(env) => daemon.dispatch(env).await,
            Err(e) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: false,
                idempotency_key: String::new(),
                payload: IpcPayload::Error {
                    code: "bad_json".into(),
                    message: e.to_string(),
                },
            },
        };
        let mut encoded = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
        encoded.push('\n');
        writer.write_all(encoded.as_bytes()).await?;
        writer.flush().await?;
    }
    Ok(())
}
