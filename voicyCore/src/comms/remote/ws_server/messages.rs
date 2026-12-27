use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;

use crate::host::target::TargetState;
use voicy_protocol::AdapterStage;

use super::actions::dispatch_action;
use super::dataset::UploadCmd;
use super::keys::{normalize_key_for_tmux, send_desktop_key};
use super::protocol::{ClientInMessage, DaemonOutMessage};
use super::{broadcast_msg, send_to_client, ClientMap, ClientSender, SharedDaemonState};

enum ResolvedTarget {
    Dictate,
    Target(Option<String>),
    InvalidSlot(u8),
}

fn resolve_target(
    is_dictate: bool,
    target: Option<&str>,
    slot: Option<u8>,
    state: &SharedDaemonState,
) -> ResolvedTarget {
    if is_dictate {
        return ResolvedTarget::Dictate;
    }

    if let Some(t) = target {
        if !t.trim().is_empty() {
            return ResolvedTarget::Target(Some(t.trim().to_string()));
        }
    }

    if let Some(s) = slot {
        let ts = TargetState::load();
        return match ts.get_slot(s).cloned() {
            Some(t) => ResolvedTarget::Target(Some(t)),
            None => ResolvedTarget::InvalidSlot(s),
        };
    }

    let active = state.active_target.lock().ok().and_then(|t| t.clone());
    ResolvedTarget::Target(active)
}

pub(super) fn handle_client_message(
    json_str: &str,
    client_id: usize,
    _client_tx: &ClientSender,
    upload_tx: &SyncSender<UploadCmd>,
    clients: &ClientMap,
    state: &SharedDaemonState,
) {
    if let Ok(msg) = serde_json::from_str::<ClientInMessage>(json_str) {
        match msg {
            ClientInMessage::Auth { .. } => {
                // AUTH is handled in the connection auth gate before handle_client_message.
            }
            ClientInMessage::DeliverText {
                text,
                is_btw,
                is_dictate,
                slot,
                target,
                press_enter,
                request_id,
            } => {
                crate::log_info!(
                    "[voicy] [ws] Received text delivery from client (len: {}, btw: {}, dictate: {}, slot: {:?})",
                    text.len(),
                    is_btw,
                    is_dictate,
                    slot
                );
                let _lock = state.input_lock.lock();

                // Resolve `__VOICY_RESEND__` here so the placeholder is never handed
                // to delivery modes (dictate / slot / none) that would type it literally.
                let is_resend = text.trim() == "__VOICY_RESEND__";
                let (effective_text, run_postprocess, effective_btw) = if is_resend {
                    match crate::host::output::get_last_delivered() {
                        Some(prev) => (prev, false, false),
                        None => {
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "resend".to_string(),
                                    success: false,
                                    message: "No previous message recorded to resend".to_string(),
                                    request_id,
                                },
                            );
                            return;
                        }
                    }
                } else {
                    (text, true, is_btw)
                };

                let (is_dictate_eff, target_str) =
                    match resolve_target(is_dictate, target.as_deref(), slot, state) {
                        ResolvedTarget::Dictate => (true, None),
                        ResolvedTarget::Target(t) => (false, t),
                        ResolvedTarget::InvalidSlot(s) => {
                            crate::utils::sound::play_rejected_sound();
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "deliver_text".to_string(),
                                    success: false,
                                    message: format!(
                                        "There are no targets attached to target {}.",
                                        s
                                    ),
                                    request_id,
                                },
                            );
                            if let Ok(mut st) = state.client_active_state.lock() {
                                *st = "idle".to_string();
                            }
                            state.is_typing.store(false, Ordering::SeqCst);
                            return;
                        }
                    };

                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = "typing".to_string();
                }
                state.is_typing.store(true, Ordering::SeqCst);
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: "typing".to_string(),
                    },
                );

                let mut final_delivered_text = effective_text.clone();
                if run_postprocess {
                    if let Some(pipeline) = state.pipeline.get() {
                        let skip_stages = pipeline.skip_stages_for_stage(AdapterStage::STT);
                        let postprocessed = pipeline.postprocess_text(
                            &effective_text,
                            effective_btw,
                            true,
                            &skip_stages,
                        );
                        if let Some(ref processed) = postprocessed {
                            final_delivered_text = processed.clone();
                            crate::host::output::deliver_text_with_options(
                                processed,
                                is_dictate_eff,
                                effective_btw,
                                true,
                                target_str.as_deref(),
                                state.log_file.as_deref(),
                                false,
                                true,
                            );
                        } else {
                            crate::host::output::deliver_text_with_mode(
                                &effective_text,
                                is_dictate_eff,
                                effective_btw,
                                true,
                                target_str.as_deref(),
                                state.log_file.as_deref(),
                                false,
                            );
                        }
                        pipeline.dispatch_text(
                            postprocessed.as_deref().unwrap_or(&effective_text),
                            is_dictate_eff,
                            effective_btw,
                            target_str.as_deref(),
                        );
                    } else {
                        crate::host::output::deliver_text_with_mode(
                            &effective_text,
                            is_dictate_eff,
                            effective_btw,
                            true,
                            target_str.as_deref(),
                            state.log_file.as_deref(),
                            false,
                        );
                    }
                } else {
                    crate::host::output::deliver_text_with_mode(
                        &effective_text,
                        is_dictate_eff,
                        effective_btw,
                        false,
                        target_str.as_deref(),
                        state.log_file.as_deref(),
                        false,
                    );
                }

                if press_enter {
                    crate::host::output::press_enter_key(
                        is_dictate_eff,
                        target_str.as_deref(),
                    );
                }

                crate::utils::sound::play_delivered_sound();

                if let Some(req_id) = request_id {
                    send_to_client(
                        clients,
                        client_id,
                        &DaemonOutMessage::ActionResult {
                            action: "deliver_text".to_string(),
                            success: true,
                            message: final_delivered_text,
                            request_id: Some(req_id),
                        },
                    );
                }

                state.is_typing.store(false, Ordering::SeqCst);
                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = "idle".to_string();
                }
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: "idle".to_string(),
                    },
                );
            }
            ClientInMessage::KeyPress {
                key,
                is_dictate,
                slot,
                target,
            } => {
                crate::log_info!("[voicy] [ws] Received key press: {}", key);
                let _lock = state.input_lock.lock();

                let target_owned =
                    match resolve_target(is_dictate, target.as_deref(), slot, state) {
                        ResolvedTarget::Dictate => None,
                        ResolvedTarget::Target(t) => t,
                        ResolvedTarget::InvalidSlot(s) => {
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "key_press".to_string(),
                                    success: false,
                                    message: format!(
                                        "There are no targets attached to target {}.",
                                        s
                                    ),
                                    request_id: None,
                                },
                            );
                            return;
                        }
                    };

                let norm_key = normalize_key_for_tmux(&key).to_string();
                let tmux_target = target_owned
                    .as_deref()
                    .filter(|t| *t != "none" && !t.is_empty());

                let result = match tmux_target {
                    Some(t) => crate::host::tmux::send_key(t, &norm_key),
                    None => send_desktop_key(&norm_key),
                };

                if let Err(e) = result {
                    send_to_client(
                        clients,
                        client_id,
                        &DaemonOutMessage::ActionResult {
                            action: "key_press".to_string(),
                            success: false,
                            message: e,
                            request_id: None,
                        },
                    );
                }
            }
            ClientInMessage::ClientState { state: client_st } => {
                crate::log_info!("[voicy] [ws] Client state update: {}", client_st);
                let lower = client_st.trim().to_lowercase();
                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = lower.clone();
                }
                let mapped = match lower.as_str() {
                    "listening" => "client_listening",
                    "transmitting" => "client_transmitting",
                    "response" => "response",
                    _ => "idle",
                };
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: mapped.to_string(),
                    },
                );
            }
            ClientInMessage::SetTtsRouting { route_to_phone } => {
                crate::log_info!(
                    "[voicy] [ws] Setting route_tts_to_phone: {}",
                    route_to_phone
                );
                state
                    .route_tts_to_phone
                    .store(route_to_phone, Ordering::SeqCst);
            }
            ClientInMessage::TtsAck {
                request_id,
                status,
                message,
            } => {
                crate::log_info!(
                    "[voicy] [ws] TTS_ACK req={} status={} msg={:?}",
                    request_id,
                    status,
                    message
                );
            }
            ClientInMessage::DatasetDumpBegin {
                dump_id,
                expected_count,
                total_bytes,
            } => {
                let _ = upload_tx.send(UploadCmd::Begin {
                    dump_id,
                    expected_count,
                    total_bytes,
                });
            }
            ClientInMessage::DatasetSampleBegin {
                dump_id,
                sample_id,
                source,
                filename,
                size_bytes,
                file_sha256,
                sample_rate,
                duration_ms,
                created_at,
            } => {
                let _ = upload_tx.send(UploadCmd::SampleBegin {
                    dump_id,
                    sample_id,
                    source,
                    filename,
                    size_bytes,
                    file_sha256,
                    sample_rate,
                    duration_ms,
                    created_at,
                });
            }
            ClientInMessage::DatasetSampleEnd { dump_id, sample_id } => {
                let _ = upload_tx.send(UploadCmd::SampleEnd { dump_id, sample_id });
            }
            ClientInMessage::DatasetDumpCommit { dump_id } => {
                let _ = upload_tx.send(UploadCmd::Commit { dump_id });
            }
            ClientInMessage::DatasetDumpAbort { dump_id } => {
                let _ = upload_tx.send(UploadCmd::Abort { dump_id });
            }
            ClientInMessage::Action {
                action,
                payload,
                request_id,
            } => {
                crate::log_info!("[voicy] [ws] Executing action: {}", action);
                let (success, message) =
                    dispatch_action(&action, payload.as_ref(), state, clients);
                crate::log_info!(
                    "[voicy] [ws] Action '{}' result: {} ({})",
                    action,
                    if success { "success" } else { "failed" },
                    message
                );
                send_to_client(
                    clients,
                    client_id,
                    &DaemonOutMessage::ActionResult {
                        action,
                        success,
                        message,
                        request_id,
                    },
                );
            }
        }
    }
}
