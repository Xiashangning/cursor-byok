//! Owns the single Node lifecycle and routes bridge frames to turns.
//!
//! One dispatcher reads every frame from the lifecycle. Application frames go
//! to the matching turn, RunInference frames go to the inference service, and
//! tool frames go to the agent-tool dependency. Control frames that belong to
//! later projects are answered with their explicit unsupported error.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};

use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use tokio_util::sync::CancellationToken;

use crate::{
    local_loop::{
        agent_tools::{AgentTools, WebTool, TOOL_DEADLINE},
        inference::InferenceService,
        ipc::{self, Direction, Frame, FrameType, OutboundFrame},
        supervisor::{ExitReason, Lifecycle, LocalLoop},
    },
    Error as ServerError, Result as ServerResult,
};

const TURN_QUEUE: usize = 64;
const SWITCH_QUEUE: usize = 64;
const SWITCH_TIMEOUT: Duration = Duration::from_secs(60);
const GENERATE_IMAGE_TOOL_DEADLINE: Duration = Duration::from_secs(125);

fn tool_deadline(tool: WebTool) -> Duration {
    match tool {
        WebTool::GenerateImage => GENERATE_IMAGE_TOOL_DEADLINE,
        WebTool::Search | WebTool::Fetch => TOOL_DEADLINE,
    }
}

/// One client KV GET requested by the Node barrier. The switch coordinator
/// resolves it against the target request's RunSSE/RunPoll route.
pub struct BlobRequest {
    pub hash: String,
    pub responder: oneshot::Sender<ServerResult<Vec<u8>>>,
}

/// Input for one Local run request.
#[derive(Clone, Debug)]
pub struct StartTurn {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub raw_request: Vec<u8>,
    pub model_selection: serde_json::Value,
    pub model_config_fingerprint: String,
    pub conversation_identity: serde_json::Value,
    pub workspace_override: serde_json::Value,
    pub switch_revision: Option<u32>,
}

/// Read-only Exec frame for the worktree observer. It is not an output or
/// a settlement path.
#[derive(Clone, Debug)]
pub struct ExecEvent {
    pub session_id: String,
    pub request_id: String,
    pub turn_id: String,
    pub event_id: String,
    pub direction: String,
    pub data: Vec<u8>,
}

pub struct LocalTurn {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub(crate) model_directory: Arc<tokio::sync::OnceCell<crate::model::ModelDirectory>>,
    frames: Mutex<mpsc::Receiver<Frame>>,
    bridge: Bridge,
    cancelled: CancellationToken,
    #[cfg(test)]
    test_client_send: Option<test::ClientSend>,
}

impl LocalTurn {
    pub async fn next(&self) -> Option<Frame> {
        self.frames.lock().await.recv().await
    }

    pub async fn send_client_message(&self, bytes: Vec<u8>) -> ServerResult<()> {
        #[cfg(test)]
        if let Some(send) = &self.test_client_send {
            return send(bytes).await;
        }
        self.bridge
            .send_client_message(&self.request_id, &self.turn_id, bytes)
            .await
    }

    pub async fn cancel(&self, reason: &str) -> ServerResult<()> {
        if self.cancelled.is_cancelled() {
            return Ok(());
        }
        self.cancelled.cancel();
        self.bridge
            .cancel_turn(&self.request_id, &self.turn_id, reason)
            .await
    }
}

#[derive(Clone)]
struct TurnSink {
    model_directory: Arc<tokio::sync::OnceCell<crate::model::ModelDirectory>>,
    session_id: String,
    turn_id: String,
    sender: mpsc::Sender<Frame>,
}

struct Process {
    lifecycle: Arc<Lifecycle>,
    turns: Mutex<HashMap<String, TurnSink>>,
    turns_changed: tokio::sync::Notify,
    /// Becomes `true` only after the lifecycle's provider/Exec and Calls
    /// recovery has finished. A new lifecycle may not start before that.
    recovery: watch::Receiver<bool>,
}

/// Test seam that holds the old lifecycle's recovery open. Production never
/// blocks it; the field exists so the overlap test can prove the gate.
#[derive(Default)]
struct RecoveryGate {
    blocked: AtomicBool,
    notify: tokio::sync::Notify,
}

impl RecoveryGate {
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if !self.blocked.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn block(&self) {
        self.blocked.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-support"))]
    fn release(&self) {
        self.blocked.store(false, Ordering::Release);
        self.notify.notify_waiters();
    }
}

#[derive(Clone, Debug)]
pub struct SwitchBlob {
    pub hash: String,
    pub bytes: Vec<u8>,
}

pub struct NodeReply {
    pub frame: Frame,
    pub blobs: Vec<SwitchBlob>,
}

pub struct BarrierReply {
    pub frame: Frame,
    pub blobs: Vec<SwitchBlob>,
}

pub struct SwitchReply {
    pub frame: Frame,
    pub blobs: Vec<SwitchBlob>,
}

#[derive(Clone)]
pub struct Bridge {
    local_loop: LocalLoop,
    model_catalog_version: String,
    inference: Arc<InferenceService>,
    tools: Arc<dyn AgentTools>,
    process: Arc<Mutex<Option<Arc<Process>>>>,
    exec_subscribers: Arc<StdMutex<Vec<mpsc::Sender<ExecEvent>>>>,
    blob_subscribers: Arc<StdMutex<Vec<mpsc::Sender<BlobRequest>>>>,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Frame>>>>,
    switch_blobs: Arc<StdMutex<HashMap<u64, Vec<SwitchBlob>>>>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
    shutdown_gate: Arc<Mutex<()>>,
    recovery_gate: Arc<RecoveryGate>,
    recovery_timeout: Duration,
}

impl Bridge {
    pub fn new(
        local_loop: LocalLoop,
        model_catalog_version: String,
        inference: Arc<InferenceService>,
        tools: Arc<dyn AgentTools>,
    ) -> Self {
        Self {
            local_loop,
            model_catalog_version,
            inference,
            tools,
            process: Arc::new(Mutex::new(None)),
            exec_subscribers: Arc::new(StdMutex::new(Vec::new())),
            blob_subscribers: Arc::new(StdMutex::new(Vec::new())),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            switch_blobs: Arc::new(StdMutex::new(HashMap::new())),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            shutdown_gate: Arc::new(Mutex::new(())),
            recovery_gate: Arc::new(RecoveryGate::default()),
            recovery_timeout: Duration::from_secs(60),
        }
    }

    pub async fn start_turn(&self, request: StartTurn) -> ServerResult<LocalTurn> {
        let process = self.ensure_process().await?;
        let generate_image_enabled = self.tools.image_generation_enabled().await;
        let (sender, receiver) = mpsc::channel(TURN_QUEUE);
        let model_directory = Arc::new(tokio::sync::OnceCell::new());
        {
            let mut turns = process.turns.lock().await;
            if self.shutting_down.load(Ordering::Acquire) {
                return Err(ServerError::Protocol("shutdown-in-progress".into()));
            }
            if turns.contains_key(&request.request_id) {
                return Err(ServerError::Protocol("request-id-in-use".into()));
            }
            turns.insert(
                request.request_id.clone(),
                TurnSink {
                    model_directory: Arc::clone(&model_directory),
                    session_id: request.session_id.clone(),
                    turn_id: request.turn_id.clone(),
                    sender,
                },
            );
        }
        let frame = OutboundFrame::new(FrameType::RunRequest, process.lifecycle.id())
            .string("request_id", request.request_id.clone())
            .string("session_id", request.session_id.clone())
            .string("turn_id", request.turn_id.clone())
            .binary(request.raw_request)
            .value("model_selection", request.model_selection)
            .string("model_config_fingerprint", request.model_config_fingerprint)
            .value("conversation_identity", request.conversation_identity)
            .value("workspace_override", request.workspace_override)
            .value(
                "switch_revision",
                request
                    .switch_revision
                    .map(|revision| json!(revision))
                    .unwrap_or(serde_json::Value::Null),
            )
            .value("generate_image_enabled", json!(generate_image_enabled));
        if let Err(error) = process.lifecycle.send(frame).await {
            process.turns.lock().await.remove(&request.request_id);
            process.turns_changed.notify_one();
            return Err(ServerError::Protocol(error.to_string()));
        }
        Ok(LocalTurn {
            model_directory,
            request_id: request.request_id,
            session_id: request.session_id,
            turn_id: request.turn_id,
            frames: Mutex::new(receiver),
            bridge: self.clone(),
            cancelled: CancellationToken::new(),
            #[cfg(test)]
            test_client_send: None,
        })
    }

    async fn send_client_message(
        &self,
        request_id: &str,
        turn_id: &str,
        bytes: Vec<u8>,
    ) -> ServerResult<()> {
        let process = self.current().await?;
        let turn = process.turns.lock().await.get(request_id).cloned();
        let Some(turn) = turn.filter(|turn| turn.turn_id == turn_id) else {
            return Err(ServerError::Protocol("stale-request".into()));
        };
        let frame = OutboundFrame::new(FrameType::ClientMessage, process.lifecycle.id())
            .string("request_id", request_id)
            .string("session_id", turn.session_id)
            .string("turn_id", turn_id)
            .binary(bytes);
        process
            .lifecycle
            .send(frame)
            .await
            .map_err(|error| ServerError::Protocol(error.to_string()))
    }

    async fn cancel_turn(&self, request_id: &str, turn_id: &str, reason: &str) -> ServerResult<()> {
        let process = self.current().await?;
        let frame = OutboundFrame::new(FrameType::RunCancel, process.lifecycle.id())
            .string("request_id", request_id)
            .string("turn_id", turn_id)
            .value(
                "reason",
                json!({"code": cancellation_code(reason), "message": reason}),
            );
        process
            .lifecycle
            .send(frame)
            .await
            .map_err(|error| ServerError::Protocol(error.to_string()))
    }

    pub fn subscribe_exec(&self) -> mpsc::Receiver<ExecEvent> {
        let (sender, receiver) = mpsc::channel(TURN_QUEUE);
        self.exec_subscribers
            .lock()
            .expect("exec subscribers")
            .push(sender);
        receiver
    }

    /// Client KV GET requests raised by the Node checkpoint barrier.
    pub fn subscribe_blob_requests(&self) -> mpsc::Receiver<BlobRequest> {
        let (sender, receiver) = mpsc::channel(SWITCH_QUEUE);
        self.blob_subscribers
            .lock()
            .expect("blob subscribers")
            .push(sender);
        receiver
    }

    async fn request_node(
        &self,
        kind: FrameType,
        fields: Vec<(&'static str, serde_json::Value)>,
        binary: Option<Vec<u8>>,
    ) -> ServerResult<NodeReply> {
        let process = self.current().await?;
        let responses = process.lifecycle.responses();
        let correlation = responses
            .allocate(Direction::RustToNode)
            .map_err(|error| ServerError::Protocol(error.to_string()))?;
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .expect("bridge pending map")
            .insert(correlation as u64, sender);
        let mut frame = OutboundFrame::new(kind, process.lifecycle.id())
            .value("correlation_id", json!(correlation));
        for (key, value) in fields {
            frame = frame.value(key, value);
        }
        if let Some(binary) = binary {
            frame = frame.binary(binary);
        }
        if let Err(error) = process.lifecycle.send(frame).await {
            self.pending
                .lock()
                .expect("bridge pending map")
                .remove(&(correlation as u64));
            let _ = responses.complete(Direction::RustToNode, correlation);
            return Err(ServerError::Protocol(error.to_string()));
        }
        match tokio::time::timeout(SWITCH_TIMEOUT, receiver).await {
            Ok(Ok(frame)) => {
                let blobs = self
                    .switch_blobs
                    .lock()
                    .expect("switch blobs")
                    .remove(&(correlation as u64))
                    .unwrap_or_default();
                Ok(NodeReply { frame, blobs })
            }
            Ok(Err(_)) => Err(ServerError::Protocol("switch-request-cancelled".into())),
            Err(_) => {
                self.pending
                    .lock()
                    .expect("bridge pending map")
                    .remove(&(correlation as u64));
                self.switch_blobs
                    .lock()
                    .expect("switch blobs")
                    .remove(&(correlation as u64));
                let _ = responses.complete(Direction::RustToNode, correlation);
                Err(ServerError::Protocol("switch-request-timeout".into()))
            }
        }
    }

    /// Drops every provider run record of one session before the next Local
    /// dispatch attempt. It is idempotent and does not write history.
    pub async fn clear_private_state(&self, session_id: &str) {
        self.inference.clear_private_state(session_id).await;
    }

    /// Cancels one Local turn after a routing publish failed. It is not the
    /// model-switch terminal path; the switch coordinator uses finish_model_switch.
    pub async fn cancel_turn_public(
        &self,
        request_id: &str,
        turn_id: &str,
        reason: &str,
    ) -> ServerResult<()> {
        self.cancel_turn(request_id, turn_id, reason).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn checkpoint_barrier(
        &self,
        request_id: Option<&str>,
        session_id: Option<&str>,
        turn_id: Option<&str>,
        switch_id: &str,
        switch_revision: u32,
        mode: &str,
        expected_cancellation: Option<serde_json::Value>,
        open: Option<serde_json::Value>,
    ) -> ServerResult<BarrierReply> {
        let mut fields = vec![
            ("request_id", json!(request_id)),
            ("session_id", json!(session_id)),
            ("turn_id", json!(turn_id)),
            ("switch_id", json!(switch_id)),
            ("switch_revision", json!(switch_revision)),
            ("mode", json!(mode)),
            (
                "expected_cancellation",
                expected_cancellation.unwrap_or(serde_json::Value::Null),
            ),
        ];
        let mut binary = None;
        if let Some(open) = open {
            let serde_json::Value::Object(open) = open else {
                return Err(ServerError::Protocol(
                    "barrier open context must be an object".into(),
                ));
            };
            for (key, value) in open {
                match key.as_str() {
                    "data_base64" => {
                        use base64::Engine;
                        let encoded = value.as_str().ok_or_else(|| {
                            ServerError::Protocol("barrier history must be base64".into())
                        })?;
                        binary = Some(
                            base64::engine::general_purpose::STANDARD
                                .decode(encoded)
                                .map_err(|error| ServerError::Protocol(error.to_string()))?,
                        );
                    }
                    "allow_create" => fields.push(("allow_create", value)),
                    "retry_context" => fields.push(("retry_context", value)),
                    "model_selection" => fields.push(("model_selection", value)),
                    "model_config_fingerprint" => fields.push(("model_config_fingerprint", value)),
                    "conversation_identity" => fields.push(("conversation_identity", value)),
                    "workspace_override" => fields.push(("workspace_override", value)),
                    _ => {
                        return Err(ServerError::Protocol(
                            "barrier open context has an unknown field".into(),
                        ))
                    }
                }
            }
        }
        self.request_node(FrameType::CheckpointBarrier, fields, binary)
            .await
            .map(|reply| BarrierReply {
                frame: reply.frame,
                blobs: reply.blobs,
            })
    }

    pub async fn finish_model_switch(
        &self,
        request_id: &str,
        turn_id: &str,
        switch_id: &str,
        switch_revision: u32,
    ) -> ServerResult<SwitchReply> {
        let fields = vec![
            ("request_id", json!(request_id)),
            ("turn_id", json!(turn_id)),
            ("switch_id", json!(switch_id)),
            ("switch_revision", json!(switch_revision)),
            (
                "reason",
                json!({"code": "model-switch", "message": "model switch"}),
            ),
        ];
        self.request_node(FrameType::FinishModelSwitch, fields, None)
            .await
            .map(|reply| SwitchReply {
                frame: reply.frame,
                blobs: reply.blobs,
            })
    }

    async fn current(&self) -> ServerResult<Arc<Process>> {
        self.process
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServerError::Protocol("local-loop-unavailable".into()))
    }

    async fn ensure_process(&self) -> ServerResult<Arc<Process>> {
        loop {
            let mut slot = self.process.lock().await;
            if self
                .shutting_down
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(ServerError::Protocol("shutdown-in-progress".into()));
            }
            if let Some(process) = slot.as_ref() {
                if process.lifecycle.is_running() {
                    return Ok(Arc::clone(process));
                }
                let process = Arc::clone(process);
                let mut recovery = process.recovery.clone();
                drop(slot);
                // The old lifecycle's Calls recovery must finish before a new
                // Node process starts new Calls, keeping recovery ordered at the
                // lifecycle boundary. A timeout is an explicit failure, never
                // permission to start while the old recovery is still running.
                if !*recovery.borrow() {
                    match tokio::time::timeout(self.recovery_timeout, recovery.changed()).await {
                        Ok(Ok(())) => {}
                        _ => {
                            return Err(ServerError::Protocol("local-loop-recovery-timeout".into()))
                        }
                    }
                }
                let mut slot = self.process.lock().await;
                if slot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &process))
                {
                    *slot = None;
                }
                continue;
            }
            let lifecycle = self
                .local_loop
                .ensure_running(&self.model_catalog_version)
                .await
                .map_err(|error| ServerError::Protocol(error.to_string()))?;
            let events = lifecycle.take_events().await;
            let (recovery_tx, recovery_rx) = watch::channel(false);
            let process = Arc::new(Process {
                lifecycle: Arc::clone(&lifecycle),
                turns: Mutex::new(HashMap::new()),
                turns_changed: tokio::sync::Notify::new(),
                recovery: recovery_rx,
            });
            if let Some(events) = events {
                spawn_dispatcher(
                    Arc::clone(&process),
                    events,
                    Arc::clone(&self.inference),
                    Arc::clone(&self.tools),
                    Arc::clone(&self.exec_subscribers),
                    Arc::clone(&self.blob_subscribers),
                    Arc::clone(&self.pending),
                    Arc::clone(&self.switch_blobs),
                    Arc::clone(&self.recovery_gate),
                    recovery_tx,
                );
            } else {
                let _ = recovery_tx.send(true);
            }
            *slot = Some(Arc::clone(&process));
            return Ok(process);
        }
    }

    /// Test seam: hold the old lifecycle's recovery before it marks calls
    /// interrupted, so a new turn can prove it waits for the gate.
    #[cfg(any(test, feature = "test-support"))]
    pub fn block_recovery_for_test(&self) {
        self.recovery_gate.block();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn release_recovery_for_test(&self) {
        self.recovery_gate.release();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_recovery_timeout_for_test(&mut self, timeout: Duration) {
        self.recovery_timeout = timeout;
    }

    /// Test seam: the running Node process id for crash/EOF injection.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn pid(&self) -> Option<u32> {
        self.current()
            .await
            .ok()
            .map(|process| process.lifecycle.pid())
    }

    /// Test seam: waits until the current Node process has been reaped.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn wait_exit(&self) -> ServerResult<super::Exit> {
        Ok(self.current().await?.lifecycle.wait_exit().await)
    }

    /// Test seam: closes the current Node stdin at a complete frame boundary.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn close_input(&self) -> ServerResult<()> {
        self.current().await?.lifecycle.close_input().await;
        Ok(())
    }

    pub async fn shutdown(&self) -> ServerResult<()> {
        let _shutdown = self.shutdown_gate.lock().await;
        self.shutting_down.store(true, Ordering::Release);
        // Keep the current process addressable until client Exec/KV replies
        // have drained; only admission of new turns is closed at this point.
        let process = self.process.lock().await.clone();
        if let Some(process) = process {
            let drain = tokio::time::timeout(Duration::from_secs(10), async {
                let active = process
                    .turns
                    .lock()
                    .await
                    .iter()
                    .map(|(id, sink)| (id.clone(), sink.turn_id.clone()))
                    .collect::<Vec<_>>();
                for (request_id, turn_id) in active {
                    self.cancel_turn(&request_id, &turn_id, "shutdown").await?;
                }
                loop {
                    let changed = process.turns_changed.notified();
                    if process.turns.lock().await.is_empty() {
                        break;
                    }
                    changed.await;
                }
                Ok::<(), ServerError>(())
            })
            .await
            .unwrap_or_else(|_| {
                Err(ServerError::Protocol(
                    "client tool drain timed out during shutdown".into(),
                ))
            });
            self.inference.close_all().await;
            let mut recovery = process.recovery.clone();
            let result = process
                .lifecycle
                .shutdown("shutdown")
                .await
                .map_err(|error| ServerError::Protocol(error.to_string()));
            if !*recovery.borrow() {
                let _ = tokio::time::timeout(Duration::from_secs(30), recovery.changed()).await;
            }
            self.process.lock().await.take();
            result?;
            drain?;
        } else {
            self.inference.close_all().await;
        }
        Ok(())
    }
}

fn cancellation_code(reason: &str) -> &'static str {
    match reason {
        "user" => "user",
        "model-switch" => "model-switch",
        "shutdown" => "shutdown",
        "timeout" => "timeout",
        "client-disconnected" => "client-disconnected",
        _ => "lifecycle-ended",
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_dispatcher(
    process: Arc<Process>,
    mut events: mpsc::Receiver<super::supervisor::ReceivedFrame>,
    inference: Arc<InferenceService>,
    tools: Arc<dyn AgentTools>,
    exec_subscribers: Arc<StdMutex<Vec<mpsc::Sender<ExecEvent>>>>,
    blob_subscribers: Arc<StdMutex<Vec<mpsc::Sender<BlobRequest>>>>,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Frame>>>>,
    switch_blobs: Arc<StdMutex<HashMap<u64, Vec<SwitchBlob>>>>,
    recovery_gate: Arc<RecoveryGate>,
    recovery_tx: watch::Sender<bool>,
) {
    tokio::spawn(async move {
        let mut tool_tasks = tokio::task::JoinSet::new();
        let mut tool_cancellations = HashMap::<u64, CancellationToken>::new();
        loop {
            let received = tokio::select! {
                completed = tool_tasks.join_next(), if !tool_tasks.is_empty() => {
                    if let Some(Ok(correlation)) = completed {
                        tool_cancellations.remove(&correlation);
                    }
                    continue;
                }
                received = events.recv() => match received {
                    Some(received) => received,
                    None => break,
                },
            };
            let frame = received.frame;
            let lifecycle = Arc::clone(&process.lifecycle);
            match frame.kind() {
                FrameType::ServerMessage | FrameType::TurnEnd | FrameType::Error => {
                    let request_id = frame.string("request_id").unwrap_or_default().to_owned();
                    let terminal = matches!(frame.kind(), FrameType::TurnEnd | FrameType::Error);
                    let sender = {
                        let turns = process.turns.lock().await;
                        turns.get(&request_id).map(|turn| turn.sender.clone())
                    };
                    if let Some(sender) = sender {
                        if sender.send(frame).await.is_err() {
                            process.turns.lock().await.remove(&request_id);
                            process.turns_changed.notify_one();
                        }
                    } else {
                        tracing::debug!(
                            target: "cursor_server::local_loop",
                            request_id,
                            "dropping a frame for an unknown turn"
                        );
                    }
                    if terminal {
                        process.turns.lock().await.remove(&request_id);
                        process.turns_changed.notify_one();
                    }
                }
                FrameType::ExecEvent => {
                    let event = ExecEvent {
                        session_id: frame.string("session_id").unwrap_or_default().to_owned(),
                        request_id: frame.string("request_id").unwrap_or_default().to_owned(),
                        turn_id: frame.string("turn_id").unwrap_or_default().to_owned(),
                        event_id: frame.u64("event_id").unwrap_or(0).to_string(),
                        direction: frame.string("direction").unwrap_or_default().to_owned(),
                        data: frame.binary().map(Vec::from).unwrap_or_default(),
                    };
                    publish_exec(&exec_subscribers, event).await;
                }
                FrameType::InferenceRunRequest => {
                    let turn = process
                        .turns
                        .lock()
                        .await
                        .get(frame.string("request_id").unwrap_or_default())
                        .filter(|turn| Some(turn.session_id.as_str()) == frame.string("session_id"))
                        .cloned();
                    if let Err(error) = inference
                        .handle_run_request(
                            &frame,
                            lifecycle.clone(),
                            turn.as_ref().map(|turn| turn.model_directory.as_ref()),
                        )
                        .await
                    {
                        tracing::warn!(
                            target: "cursor_server::local_loop",
                            %error,
                            "inference run request failed"
                        );
                    }
                }
                FrameType::InferenceInvoke => {
                    if let Err(error) = inference.handle_invoke(&frame, lifecycle).await {
                        tracing::warn!(
                            target: "cursor_server::local_loop",
                            %error,
                            "inference invoke failed"
                        );
                    }
                }
                FrameType::InferenceCancel => {
                    let _ = inference
                        .handle_cancel(&frame, Arc::clone(&lifecycle))
                        .await;
                }
                FrameType::InferenceFinish => {
                    let _ = inference
                        .handle_finish(&frame, Arc::clone(&lifecycle))
                        .await;
                }
                FrameType::AgentToolRequest => {
                    let tools = Arc::clone(&tools);
                    let lifecycle = Arc::clone(&lifecycle);
                    let correlation = frame.u64("correlation_id").expect("validated tool request");
                    let cancel = CancellationToken::new();
                    tool_cancellations.insert(correlation, cancel.clone());
                    tool_tasks.spawn(async move {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {}
                            _ = handle_tool_request(tools, lifecycle, frame) => {}
                        }
                        correlation
                    });
                }
                FrameType::AgentToolCancel => {
                    if let Some(cancel) = frame
                        .u64("request_correlation_id")
                        .and_then(|id| tool_cancellations.remove(&id))
                    {
                        cancel.cancel();
                    }
                }
                // The Node barrier asks Rust for one client KV GET. The switch
                // coordinator owns the target request route and resolves it.
                FrameType::CheckpointBlob => {
                    let (Some(correlation), Some(hash)) =
                        (frame.u64("correlation_id"), frame.string("hash"))
                    else {
                        continue;
                    };
                    let hash = hash.to_owned();
                    let completion = pending
                        .lock()
                        .expect("bridge pending map")
                        .contains_key(&correlation);
                    if completion && frame.binary().is_some_and(|bytes| !bytes.is_empty()) {
                        switch_blobs
                            .lock()
                            .expect("switch blobs")
                            .entry(correlation)
                            .or_default()
                            .push(SwitchBlob {
                                hash,
                                bytes: frame.binary().unwrap_or_default().to_vec(),
                            });
                        continue;
                    }
                    let (responder, receiver) = oneshot::channel();
                    let mut pending_request = Some(BlobRequest {
                        hash: hash.clone(),
                        responder,
                    });
                    let senders = blob_subscribers.lock().expect("blob subscribers").clone();
                    for sender in senders {
                        let Some(request) = pending_request.take() else {
                            break;
                        };
                        match sender.try_send(request) {
                            Ok(()) => break,
                            Err(tokio::sync::mpsc::error::TrySendError::Full(request)) => {
                                pending_request = Some(request);
                            }
                            Err(tokio::sync::mpsc::error::TrySendError::Closed(request)) => {
                                pending_request = Some(request);
                            }
                        }
                    }
                    let lifecycle = Arc::clone(&lifecycle);
                    tokio::spawn(async move {
                        match pending_request {
                            Some(request) => {
                                let _ = request.responder.send(Err(ServerError::Protocol(
                                    "checkpoint-blob-unavailable".into(),
                                )));
                                send_blob_error(
                                    &lifecycle,
                                    correlation,
                                    "checkpoint-blob-unavailable",
                                    "no request-scoped blob route is active",
                                )
                                .await;
                            }
                            None => match tokio::time::timeout(Duration::from_secs(35), receiver)
                                .await
                            {
                                Ok(Ok(Ok(bytes))) => {
                                    send_blob_reply(&lifecycle, correlation, &hash, bytes).await;
                                }
                                Ok(Ok(Err(error))) => {
                                    let message = error.to_string();
                                    let code = if message.contains("checkpoint-blob-missing") {
                                        "checkpoint-blob-missing"
                                    } else if message.contains("checkpoint-blob-timeout") {
                                        "checkpoint-blob-timeout"
                                    } else if message.contains("checkpoint-blob-invalid") {
                                        "checkpoint-blob-invalid"
                                    } else {
                                        "checkpoint-blob-unavailable"
                                    };
                                    send_blob_error(&lifecycle, correlation, code, &message).await;
                                }
                                _ => {
                                    send_blob_error(
                                        &lifecycle,
                                        correlation,
                                        "checkpoint-blob-timeout",
                                        "client KV GET timed out",
                                    )
                                    .await;
                                }
                            },
                        }
                    });
                }
                FrameType::CheckpointResult | FrameType::SwitchModelResult => {
                    let Some(correlation) = frame.u64("response_to") else {
                        tracing::debug!(
                            target: "cursor_server::local_loop",
                            "dropping a switch response without response_to"
                        );
                        continue;
                    };
                    let sender = pending
                        .lock()
                        .expect("bridge pending map")
                        .remove(&correlation);
                    if let Some(sender) = sender {
                        let _ = sender.send(frame);
                    } else {
                        tracing::debug!(
                            target: "cursor_server::local_loop",
                            correlation,
                            "dropping a stale switch response"
                        );
                    }
                }
                FrameType::CheckpointBarrier | FrameType::FinishModelSwitch => {
                    tracing::debug!(
                        target: "cursor_server::local_loop",
                        frame = ?frame.kind(),
                        "dropping a Node-unsupported request frame"
                    );
                }
                FrameType::ShutdownAck => {}
                other => {
                    tracing::debug!(
                        target: "cursor_server::local_loop",
                        frame = ?other,
                        "dropping an unhandled bridge frame"
                    );
                }
            }
        }
        tool_tasks.shutdown().await;
        let exit = process.lifecycle.wait_exit().await;
        recovery_gate.wait().await;
        if exit.reason == ExitReason::Shutdown {
            inference.close_lifecycle(process.lifecycle.id()).await;
        } else {
            inference.recover_interrupted(process.lifecycle.id()).await;
            inference.close_lifecycle(process.lifecycle.id()).await;
        }
        let mut turns = process.turns.lock().await;
        turns.clear();
        drop(turns);
        process.turns_changed.notify_one();
        pending.lock().expect("bridge pending map").clear();
        switch_blobs.lock().expect("switch blobs").clear();
        let _ = recovery_tx.send(true);
    });
}

async fn publish_exec(subscribers: &StdMutex<Vec<mpsc::Sender<ExecEvent>>>, event: ExecEvent) {
    // A read-only observer must not silently lose a frame. Sending awaits the
    // bounded subscriber queue, so a slow observer applies backpressure
    // instead of dropping the event or blocking server_message delivery.
    let senders = subscribers.lock().expect("exec subscribers").clone();
    for sender in &senders {
        if sender.send(event.clone()).await.is_err() {
            subscribers
                .lock()
                .expect("exec subscribers")
                .retain(|candidate| !candidate.same_channel(sender));
        }
    }
}

async fn handle_tool_request(tools: Arc<dyn AgentTools>, lifecycle: Arc<Lifecycle>, frame: Frame) {
    let tool_name = frame.string("tool").unwrap_or_default().to_owned();
    let correlation = frame
        .u64("correlation_id")
        .expect("AGENT_TOOL_REQUEST_REQUIRED guarantees correlation_id");
    let Some(tool) = WebTool::parse(&tool_name) else {
        let _ = reply_error(
            &lifecycle,
            &frame,
            "unsupported-tool",
            "never",
            "the local loop only proxies WebSearch, WebFetch, and GenerateImage",
        )
        .await;
        return;
    };
    let arguments = frame.binary().map(Vec::from).unwrap_or_default();
    let result = tokio::time::timeout(tool_deadline(tool), async {
        if tool == WebTool::GenerateImage && !tools.image_generation_enabled().await {
            return Err(ServerError::Protocol(
                "image generation is not configured".into(),
            ));
        }
        tools.run(tool, arguments).await
    })
    .await;
    let frame = match result {
        Ok(Ok(bytes)) => OutboundFrame::new(FrameType::AgentToolResult, lifecycle.id())
            .value("response_to", json!(correlation))
            .string("tool", tool_name)
            .binary(bytes)
            .value("error", serde_json::Value::Null),
        Ok(Err(error)) => {
            let (code, retry) = super::agent_tools::rpc_error(&error);
            OutboundFrame::new(FrameType::AgentToolResult, lifecycle.id())
                .value("response_to", json!(correlation))
                .string("tool", tool_name)
                .value("data_base64", serde_json::Value::Null)
                .value(
                    "error",
                    json!({
                        "code": code,
                        "message": error.to_string(),
                        "retry": retry,
                    }),
                )
        }
        Err(_) => {
            tracing::warn!(
                target: "cursor_server::local_loop",
                tool = tool_name,
                "agent tool request exceeded its deadline"
            );
            OutboundFrame::new(FrameType::AgentToolResult, lifecycle.id())
                .value("response_to", json!(correlation))
                .string("tool", tool_name)
                .value("data_base64", serde_json::Value::Null)
                .value(
                    "error",
                    json!({
                        "code": "deadline_exceeded",
                        "message": "agent tool request exceeded its deadline",
                        "retry": "new-request",
                    }),
                )
        }
    };
    let _ = lifecycle.send(frame).await;
}

async fn send_blob_reply(lifecycle: &Lifecycle, correlation_id: u64, hash: &str, data: Vec<u8>) {
    let frame = OutboundFrame::new(FrameType::CheckpointBlob, lifecycle.id())
        .value("response_to", json!(correlation_id))
        .string("hash", hash.to_owned())
        .binary(data);
    let _ = lifecycle.send(frame).await;
}

async fn send_blob_error(lifecycle: &Lifecycle, correlation_id: u64, code: &str, message: &str) {
    let frame = OutboundFrame::new(FrameType::Error, lifecycle.id())
        .value("correlation_id", json!(correlation_id))
        .string("code", code.to_owned())
        .string("message", message.chars().take(4096).collect::<String>())
        .string("retry", "never");
    let _ = lifecycle.send(frame).await;
}

async fn reply_error(
    lifecycle: &Lifecycle,
    request: &Frame,
    code: &str,
    retry: &str,
    message: &str,
) -> std::result::Result<(), ipc::Error> {
    let mut frame = OutboundFrame::new(FrameType::Error, lifecycle.id())
        .string("code", code)
        .string("message", message)
        .string("retry", retry);
    if let Some(correlation) = request.u64("correlation_id") {
        frame = frame.value("correlation_id", json!(correlation));
    }
    if let Some(request_id) = request.string("request_id") {
        frame = frame.string("request_id", request_id);
    }
    lifecycle.send(frame).await
}

#[cfg(test)]
pub(crate) mod test {
    use super::*;

    pub type ClientSend = Arc<
        dyn Fn(Vec<u8>) -> futures_util::future::BoxFuture<'static, ServerResult<()>> + Send + Sync,
    >;

    pub fn turn(
        bridge: Bridge,
        request_id: &str,
        session_id: &str,
        turn_id: &str,
        send: ClientSend,
    ) -> (LocalTurn, mpsc::Sender<Frame>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            LocalTurn {
                model_directory: Default::default(),
                request_id: request_id.into(),
                session_id: session_id.into(),
                turn_id: turn_id.into(),
                frames: Mutex::new(receiver),
                bridge,
                cancelled: CancellationToken::new(),
                test_client_send: Some(send),
            },
            sender,
        )
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_loop/bridge.rs"]
mod tests;
