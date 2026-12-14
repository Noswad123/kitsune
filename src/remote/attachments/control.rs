//! One bounded auxiliary worker per connection; never runs on the stream thread.
use super::*;
use crate::remote::control::{self, ControlOperation};

fn response_error(value: &serde_json::Value) -> Outcome<()> {
    if let Some(body) = value.get("error") {
        return Err(serde_json::from_value(body.clone())
            .unwrap_or_else(|_| error("attachment_control", "invalid remote rejection")));
    }
    Ok(())
}

pub(super) fn describe(endpoint: &Endpoint, cancelled: &AtomicBool) -> Outcome<RuntimeDescription> {
    let value = control::execute(endpoint, &ControlOperation::Describe, cancelled)
        .map_err(|e| error(e.code, e.message))?;
    response_error(&value)?;
    // execute's strict validator already bounds identity, unique workspace IDs,
    // metadata, JSON size, session, and runtime-control version.
    serde_json::from_value(value["result"]["runtime"].clone())
        .map_err(|_| error("attachment_discovery", "invalid runtime description"))
}

fn refresh(endpoint: &Endpoint, shared: &Mutex<Shared>, cancelled: &AtomicBool) -> Outcome<()> {
    let result = describe(endpoint, cancelled);
    let mut state = lock(shared);
    state.inventory_revision += 1;
    let result = match result {
        Ok(runtime) => {
            if runtime.incarnation != state.info.expected_incarnation
                || runtime.session != state.info.session
            {
                let e = error(
                    "runtime_incarnation_mismatch",
                    "remote owner/session changed; binding invalidated, not rebound",
                );
                state.inventory_error = Some(e.clone());
                state.info.error = Some(e.clone());
                state.phase(AttachmentPhase::Closing);
                cancelled.store(true, Ordering::Release);
                state.metadata_changed();
                return Err(e);
            }
            state.runtime = Some(runtime);
            state.inventory_at = Some(Instant::now());
            state.inventory_error = None;
            Ok(())
        }
        Err(e) => {
            // The one-shot validator rejects a changed session before returning
            // a typed description. Invalid identity/envelope cannot be trusted.
            if e.code == "remote_invalid_response" {
                state.info.error = Some(e.clone());
                state.phase(AttachmentPhase::Closing);
                cancelled.store(true, Ordering::Release);
            }
            state.inventory_error = Some(e.clone());
            Err(e)
        }
    };
    state.metadata_changed();
    result
}

pub(super) fn run(
    endpoint: Endpoint,
    shared: Arc<Mutex<Shared>>,
    cancelled: &AtomicBool,
    wake: &Wake,
) {
    while !cancelled.load(Ordering::Acquire) {
        let job = {
            let mut state = lock(&shared);
            if state.info.phase != AttachmentPhase::Ready {
                None
            } else if let Some(id) = if state.fence.as_ref().is_none_or(|fence| fence.acknowledged)
            {
                state.pending_focus.take()
            } else {
                None
            } {
                state.refreshing = true;
                let status = state
                    .focus
                    .iter_mut()
                    .find(|s| s.operation.operation_id == id);
                let job = status.map(|status| {
                    status.state = AttachmentFocusState::Running;
                    Some(status.clone())
                });
                state.metadata_changed();
                job
            } else if state.refresh_requested
                || state
                    .control_completed
                    .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL)
            {
                state.refresh_requested = false;
                state.refreshing = true;
                state.metadata_changed();
                Some(None)
            } else {
                None
            }
        };
        let Some(focus) = job else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        wake.signal();
        if let Some(status) = focus {
            // Revalidate the actual owner/session and exact unique ID immediately
            // before issuing the single checked mutation. No focus is retried.
            let mut unknown_outcome = false;
            let result = refresh(&endpoint, &shared, cancelled).and_then(|()| {
                let state = lock(&shared);
                if state
                    .runtime
                    .as_ref()
                    .is_none_or(|runtime| !contains_focus(runtime, &status.focus, status.legacy))
                {
                    return Err(error(
                        "attachment_focus_fence",
                        "exact focus target no longer uniquely exists in the bound runtime",
                    ));
                }
                drop(state);
                let operation = if status.legacy {
                    ControlOperation::FocusWorkspace {
                        workspace_id: status.focus.workspace_id().to_owned(),
                        expected_incarnation: status.expected_incarnation.clone(),
                    }
                } else {
                    ControlOperation::FocusTarget {
                        target: status.focus.clone(),
                        expected_incarnation: status.expected_incarnation.clone(),
                    }
                };
                let value = control::execute(&endpoint, &operation, cancelled).map_err(|e| {
                    unknown_outcome = true;
                    error(e.code, e.message)
                })?;
                response_error(&value)
            });
            {
                let mut state = lock(&shared);
                if unknown_outcome {
                    state.info.error = result.as_ref().err().cloned();
                    state.phase(AttachmentPhase::Closing);
                    cancelled.store(true, Ordering::Release);
                }
                if let Some(current) = state
                    .focus
                    .iter_mut()
                    .find(|s| s.operation == status.operation)
                {
                    current.state = if result.is_ok() {
                        AttachmentFocusState::Succeeded
                    } else {
                        AttachmentFocusState::Failed
                    };
                    current.error = result.err();
                }
                state.trim_focus();
                if state.pending_focus.is_none()
                    && !unknown_outcome
                    && !cancelled.load(Ordering::Acquire)
                {
                    state.fence = None;
                    state.input_gate_closed = false;
                }
                state.metadata_changed();
            }
            wake.signal();
            // ACK is already terminal. Describe failure/cancellation only affects
            // inventory and must never rewrite that acknowledged outcome.
            if !cancelled.load(Ordering::Acquire) {
                let _ = refresh(&endpoint, &shared, cancelled);
            }
        } else {
            let _ = refresh(&endpoint, &shared, cancelled);
        }
        {
            let mut state = lock(&shared);
            state.refreshing = false;
            state.control_completed = Some(Instant::now());
            state.metadata_changed();
        }
        wake.signal();
    }
}
