//! Single-writer daemon actor loop: serializes ALL mutations to `cockpit.db` with a dedicated
//! priority shutdown queue so snapshot polls can never block `X-Ultra-Kill` or stop commands.

use tokio::sync::{mpsc, oneshot, watch};
use ultra_contract::{CockpitSnapshot, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse, PROTOCOL_VERSION};
use ultra_engine::{CockpitEngine, SleepDetection, read_host_clock};
use ultra_gates::run_host_doctor;

enum ActorMsg {
    Command {
        envelope: IpcEnvelope,
        reply: oneshot::Sender<IpcResponse>,
    },
    ClockTick {
        reply: oneshot::Sender<Result<SleepDetection, String>>,
    },
}

#[derive(Clone)]
pub struct DaemonHandle {
    priority_tx: mpsc::UnboundedSender<ActorMsg>,
    normal_tx: mpsc::Sender<ActorMsg>,
    snapshot_rx: watch::Receiver<CockpitSnapshot>,
}

impl DaemonHandle {
    pub fn spawn(mut engine: CockpitEngine) -> Result<Self, ultra_engine::EngineError> {
        let initial_clock = read_host_clock();
        let initial_doctor = run_host_doctor();
        let _ = engine.reaper_clock_tick(&initial_clock, 5);
        let initial_snap =
            engine.capture_snapshot(initial_clock.wall_s, true, initial_doctor)?;

        let (snap_tx, snap_rx) = watch::channel(initial_snap);
        let (priority_tx, mut priority_rx) = mpsc::unbounded_channel::<ActorMsg>();
        let (normal_tx, mut normal_rx) = mpsc::channel::<ActorMsg>(64);

        tokio::spawn(async move {
            let mut cached_doctor = run_host_doctor();
            loop {
                // Strictly bias toward priority_rx so shutdown/kill commands preempt normal reads/writes!
                let msg = tokio::select! {
                    biased;
                    Some(m) = priority_rx.recv() => m,
                    Some(m) = normal_rx.recv() => m,
                    else => break,
                };
                let now = read_host_clock();
                match msg {
                    ActorMsg::ClockTick { reply } => {
                        let res = engine
                            .reaper_clock_tick(&now, 5)
                            .map(|(det, _)| det)
                            .map_err(|e| e.to_string());
                        if let Ok(snap) =
                            engine.capture_snapshot(now.wall_s, true, cached_doctor.clone())
                        {
                            let _ = snap_tx.send(snap);
                        }
                        let _ = reply.send(res);
                    }
                    ActorMsg::Command { envelope, reply } => {
                        if matches!(envelope.request, IpcRequest::RunDoctor) {
                            cached_doctor = run_host_doctor();
                        }
                        let resp = handle_envelope(&mut engine, envelope, now.wall_s, &cached_doctor);
                        if let Ok(snap) =
                            engine.capture_snapshot(now.wall_s, true, cached_doctor.clone())
                        {
                            let _ = snap_tx.send(snap);
                        }
                        let _ = reply.send(resp);
                    }
                }
            }
        });

        Ok(Self {
            priority_tx,
            normal_tx,
            snapshot_rx: snap_rx,
        })
    }

    pub fn subscribe_snapshots(&self) -> watch::Receiver<CockpitSnapshot> {
        self.snapshot_rx.clone()
    }

    pub fn latest_snapshot(&self) -> CockpitSnapshot {
        self.snapshot_rx.borrow().clone()
    }

    pub async fn dispatch_priority(&self, envelope: IpcEnvelope) -> IpcResponse {
        let idem = envelope.idempotency_key.clone();
        let (tx, rx) = oneshot::channel();
        if self
            .priority_tx
            .send(ActorMsg::Command {
                envelope,
                reply: tx,
            })
            .is_err()
        {
            return error_resp(idem, "daemon_stopped", "Daemon actor channel closed");
        }
        rx.await
            .unwrap_or_else(|_| error_resp(idem, "actor_dropped", "Daemon actor dropped reply"))
    }

    pub async fn dispatch(&self, envelope: IpcEnvelope) -> IpcResponse {
        if matches!(envelope.request, IpcRequest::RequestStop { .. } | IpcRequest::StopTargets { .. }) {
            return self.dispatch_priority(envelope).await;
        }
        let idem = envelope.idempotency_key.clone();
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::Command {
                envelope,
                reply: tx,
            })
            .await
            .is_err()
        {
            return error_resp(idem, "daemon_stopped", "Daemon actor channel closed");
        }
        rx.await
            .unwrap_or_else(|_| error_resp(idem, "actor_dropped", "Daemon actor dropped reply"))
    }

    pub async fn trigger_clock_tick(&self) -> Result<SleepDetection, String> {
        let (tx, rx) = oneshot::channel();
        self.priority_tx
            .send(ActorMsg::ClockTick { reply: tx })
            .map_err(|_| "Daemon closed".to_string())?;
        rx.await.map_err(|_| "Daemon dropped clock tick".to_string())?
    }
}

fn handle_envelope(
    engine: &mut CockpitEngine,
    envelope: IpcEnvelope,
    now_wall_s: i64,
    doctor: &ultra_contract::DoctorReport,
) -> IpcResponse {
    if envelope.protocol_version != PROTOCOL_VERSION {
        return error_resp(
            envelope.idempotency_key,
            "protocol_mismatch",
            &format!(
                "expected protocol v{}, received v{}",
                PROTOCOL_VERSION, envelope.protocol_version
            ),
        );
    }
    let idem = envelope.idempotency_key;
    match envelope.request {
        IpcRequest::Ping => IpcResponse {
            protocol_version: PROTOCOL_VERSION,
            ok: true,
            idempotency_key: idem,
            payload: IpcPayload::Pong {
                daemon_pid: std::process::id(),
                ledger_version: engine.schema_version(),
            },
        },
        IpcRequest::GetSnapshot | IpcRequest::RunDoctor => {
            match engine.capture_snapshot(now_wall_s, true, doctor.clone()) {
                Ok(snap) => IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Snapshot(Box::new(snap)),
                },
                Err(e) => error_resp(idem, "snapshot_error", &e.to_string()),
            }
        }
        IpcRequest::RequestLease {
            owner_id,
            accelerator,
            ttl_s,
            tail_s,
            job_label,
            replacing_lease_id,
        } => match engine.request_lease(
            &idem,
            &owner_id,
            accelerator,
            ttl_s,
            tail_s,
            &job_label,
            replacing_lease_id.as_deref(),
            now_wall_s,
        ) {
            Ok((Some(lease_id), decision)) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::LeaseAdmitted { lease_id, decision },
            },
            Ok((None, decision)) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: false,
                idempotency_key: idem,
                payload: IpcPayload::LeaseRejected { decision },
            },
            Err(e) => error_resp(idem, "admission_error", &e.to_string()),
        },
        request @ (IpcRequest::RequestStop { .. } | IpcRequest::StopTargets { .. }) => {
            let result = match request {
                IpcRequest::StopTargets { lease_ids, reason } => engine.writer_mut()
                    .stop_targets(&idem, &lease_ids, &reason, now_wall_s)
                    .map_err(ultra_engine::EngineError::from),
                IpcRequest::RequestStop { lease_id, reason } =>
                    engine.request_stop(&idem, lease_id.as_deref(), &reason, now_wall_s),
                _ => unreachable!(),
            };
            match result {
                Ok((outcome, affected_lease_ids, outbox_ids)) => IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::StopAccepted {
                        outcome,
                        affected_lease_ids,
                        outbox_ids,
                    },
                },
                Err(e) => error_resp(idem, "stop_error", &e.to_string()),
            }
        }
        IpcRequest::ConfirmRelease {
            lease_id,
            confirmed_wall_s,
        } => match engine.confirm_release(&lease_id, confirmed_wall_s) {
            Ok(()) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: format!("Lease {lease_id} release confirmed; 1,200 s cooldown started"),
                },
            },
            Err(e) => error_resp(idem, "confirm_release_error", &e.to_string()),
        },
        IpcRequest::RecordBalanceRefresh {
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        } => match engine.record_balance_refresh(
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        ) {
            Ok(()) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: "Balance refreshed".into(),
                },
            },
            Err(e) => error_resp(idem, "balance_error", &e.to_string()),
        },
        IpcRequest::RecordGate {
            gate_id,
            status,
            evidence_summary,
            detail,
        } => match engine.record_gate(
            &gate_id,
            status,
            None,
            &evidence_summary,
            &detail,
            now_wall_s,
        ) {
            Ok(seq) => IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: format!("Gate {gate_id} logged at seq {seq}"),
                },
            },
            Err(e) => error_resp(idem, "gate_error", &e.to_string()),
        },
        IpcRequest::TriggerReconcile => {
            let clk = read_host_clock();
            match engine.reaper_clock_tick(&clk, 5) {
                Ok((det, _)) => IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Ack {
                        message: format!("Clock reconcile tick: {det:?}"),
                    },
                },
                Err(e) => error_resp(idem, "reconcile_error", &e.to_string()),
            }
        }
    }
}

fn error_resp(idempotency_key: String, code: &str, message: &str) -> IpcResponse {
    IpcResponse {
        protocol_version: PROTOCOL_VERSION,
        ok: false,
        idempotency_key,
        payload: IpcPayload::Error {
            code: code.to_string(),
            message: message.to_string(),
        },
    }
}
