use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use redb::{Database, ReadableDatabase, ReadableTable};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    #[error("provider error: {0}")]
    Provider(String),
    #[error("tool `{tool_name}` failed: {message}")]
    Tool { tool_name: String, message: String },
    #[error("store error: {0}")]
    Store(String),
    #[error("tool `{0}` is not registered")]
    ToolNotRegistered(String),
    #[error("provider did not return a final response within {0} iterations")]
    IterationLimit(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnInput {
    pub session_id: String,
    pub agent_id: String,
    pub user_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOutput {
    pub session_id: String,
    pub agent_id: String,
    pub final_text: String,
    pub events: Vec<RuntimeEvent>,
    pub tool_results: Vec<ToolResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeEvent {
    OutboundResponse {
        session_id: String,
        agent_id: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    Telegram,
    Other(String),
}

impl ChannelKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Telegram => "telegram",
            Self::Other(kind) => kind.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContinuationIdentity {
    pub provider: ChannelKind,
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub message_id: Option<String>,
    pub correlation_id: Option<String>,
}

impl ChannelContinuationIdentity {
    pub fn session_id(&self) -> String {
        let base = format!("channel:{}:chat:{}", self.provider.as_str(), self.chat_id);
        match &self.thread_id {
            Some(thread_id) if !thread_id.is_empty() => format!("{base}:thread:{thread_id}"),
            _ => base,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelTurnInput {
    pub origin: ChannelContinuationIdentity,
    pub agent_id: String,
    pub user_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramInboundMessage {
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub message_id: String,
    pub correlation_id: Option<String>,
    pub text: String,
}

impl TelegramInboundMessage {
    pub fn channel_identity(&self) -> ChannelContinuationIdentity {
        ChannelContinuationIdentity {
            provider: ChannelKind::Telegram,
            chat_id: self.chat_id.clone(),
            thread_id: self.thread_id.clone(),
            user_id: self.user_id.clone(),
            message_id: Some(self.message_id.clone()),
            correlation_id: self.correlation_id.clone(),
        }
    }

    pub fn into_channel_turn(self, agent_id: impl Into<String>) -> ChannelTurnInput {
        ChannelTurnInput {
            origin: self.channel_identity(),
            agent_id: agent_id.into(),
            user_message: self.text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub tool_name: String,
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRequest {
    pub session_id: String,
    pub agent_id: String,
    pub messages: Vec<ContextMessage>,
    pub tool_results: Vec<ToolResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderResponse {
    pub final_text: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

impl ProviderResponse {
    pub fn final_text(text: impl Into<String>) -> Self {
        Self {
            final_text: Some(text.into()),
            tool_calls: Vec::new(),
        }
    }

    pub fn tool_calls(calls: impl IntoIterator<Item = ToolCall>) -> Self {
        Self {
            final_text: None,
            tool_calls: calls.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub max_tool_iterations: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_tool_iterations: 4,
        }
    }
}

#[async_trait]
pub trait AgentProvider: Send + Sync + Clone + 'static {
    async fn complete(&self, request: ProviderRequest) -> Result<ProviderResponse, RuntimeError>;
}

#[async_trait]
pub trait ToolExecutor: Send + Sync + 'static {
    async fn execute(&self, call: ToolCall) -> Result<ToolResult, RuntimeError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolPermissionDecision {
    Allow,
    Deny { reason: String },
    RequireApproval { reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolAuthorizationRequest {
    pub call_id: String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub session_id: Option<String>,
    pub channel_origin: Option<ChannelContinuationIdentity>,
}

#[async_trait]
pub trait ToolAuthorizationBoundary: Send + Sync + 'static {
    async fn authorize(&self, request: ToolAuthorizationRequest) -> ToolPermissionDecision;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthorizationAuditRecord {
    pub audit_id: String,
    pub sequence: u64,
    pub decision: ToolPermissionDecision,
    pub tool_name: String,
    pub call_id: String,
    pub session_id: Option<String>,
    pub channel_origin: Option<ChannelContinuationIdentity>,
    pub reason: Option<String>,
}

impl AuthorizationAuditRecord {
    pub fn new(
        sequence: u64,
        decision: ToolPermissionDecision,
        request: &ToolAuthorizationRequest,
    ) -> Self {
        Self {
            audit_id: new_record_id(),
            sequence,
            reason: permission_decision_reason(&decision),
            decision,
            tool_name: request.tool_name.clone(),
            call_id: request.call_id.clone(),
            session_id: request.session_id.clone(),
            channel_origin: request.channel_origin.clone(),
        }
    }
}

#[async_trait]
pub trait AuthorizationAuditStore: Send + Sync + Clone + 'static {
    async fn append_authorization_audit(
        &self,
        record: AuthorizationAuditRecord,
    ) -> Result<(), RuntimeError>;

    async fn list_authorization_audits(
        &self,
    ) -> Result<Vec<AuthorizationAuditRecord>, RuntimeError>;

    async fn authorization_audits_for_session(
        &self,
        session_id: &str,
    ) -> Result<Vec<AuthorizationAuditRecord>, RuntimeError> {
        Ok(self
            .list_authorization_audits()
            .await?
            .into_iter()
            .filter(|record| record.session_id.as_deref() == Some(session_id))
            .collect())
    }

    async fn authorization_audits_for_tool(
        &self,
        tool_name: &str,
    ) -> Result<Vec<AuthorizationAuditRecord>, RuntimeError> {
        Ok(self
            .list_authorization_audits()
            .await?
            .into_iter()
            .filter(|record| record.tool_name == tool_name)
            .collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutboundDeliveryStatus {
    Queued,
    Sent,
    Failed,
    RetryScheduled,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDeliveryRecord {
    pub delivery_id: String,
    pub session_id: String,
    pub channel_origin: Option<ChannelContinuationIdentity>,
    pub payload_text: String,
    pub status: OutboundDeliveryStatus,
    pub attempt_count: u32,
    pub max_attempts: u32,
    pub retry_after: Option<String>,
    pub last_error: Option<String>,
    pub linked_runtime_event_id: Option<String>,
    pub provider_message_id: Option<String>,
}

impl OutboundDeliveryRecord {
    pub fn queued(
        delivery_id: impl Into<String>,
        session_id: impl Into<String>,
        channel_origin: Option<ChannelContinuationIdentity>,
        payload_text: impl Into<String>,
        linked_runtime_event_id: Option<impl Into<String>>,
    ) -> Self {
        Self {
            delivery_id: delivery_id.into(),
            session_id: session_id.into(),
            channel_origin,
            payload_text: payload_text.into(),
            status: OutboundDeliveryStatus::Queued,
            attempt_count: 0,
            max_attempts: 3,
            retry_after: None,
            last_error: None,
            linked_runtime_event_id: linked_runtime_event_id.map(Into::into),
            provider_message_id: None,
        }
    }

    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    pub fn mark_sent(&mut self, provider_message_id: Option<impl Into<String>>) {
        self.status = OutboundDeliveryStatus::Sent;
        self.attempt_count += 1;
        self.retry_after = None;
        self.last_error = None;
        self.provider_message_id = provider_message_id.map(Into::into);
    }

    pub fn mark_cancelled(&mut self, reason: impl Into<String>) {
        self.status = OutboundDeliveryStatus::Cancelled;
        self.retry_after = None;
        self.last_error = Some(reason.into());
    }
}

#[async_trait]
pub trait OutboundDeliveryStore: Send + Sync + Clone + 'static {
    async fn put_outbound_delivery(
        &self,
        record: OutboundDeliveryRecord,
    ) -> Result<(), RuntimeError>;

    async fn outbound_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<Option<OutboundDeliveryRecord>, RuntimeError>;

    async fn list_outbound_deliveries(&self) -> Result<Vec<OutboundDeliveryRecord>, RuntimeError>;

    async fn outbound_deliveries_for_session(
        &self,
        session_id: &str,
        status: Option<OutboundDeliveryStatus>,
    ) -> Result<Vec<OutboundDeliveryRecord>, RuntimeError> {
        Ok(self
            .list_outbound_deliveries()
            .await?
            .into_iter()
            .filter(|record| record.session_id == session_id)
            .filter(|record| status.is_none_or(|status| record.status == status))
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundRetryPolicy {
    max_attempts: u32,
    backoff_schedule: Vec<String>,
}

impl OutboundRetryPolicy {
    pub fn new(
        max_attempts: u32,
        backoff_schedule: impl IntoIterator<Item = impl ToString>,
    ) -> Self {
        Self {
            max_attempts,
            backoff_schedule: backoff_schedule
                .into_iter()
                .map(|value| value.to_string())
                .collect(),
        }
    }

    pub fn record_failure(
        &self,
        delivery: &mut OutboundDeliveryRecord,
        error: impl Into<String>,
    ) -> Result<(), RuntimeError> {
        delivery.attempt_count += 1;
        delivery.last_error = Some(error.into());
        let max_attempts = delivery.max_attempts.min(self.max_attempts);
        if delivery.attempt_count >= max_attempts {
            delivery.status = OutboundDeliveryStatus::Failed;
            delivery.retry_after = None;
        } else {
            delivery.status = OutboundDeliveryStatus::RetryScheduled;
            let backoff_index = delivery.attempt_count.saturating_sub(1) as usize;
            delivery.retry_after = self
                .backoff_schedule
                .get(backoff_index)
                .cloned()
                .or_else(|| self.backoff_schedule.last().cloned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeOutboundDeliverySink {
    result: Result<String, String>,
}

impl FakeOutboundDeliverySink {
    pub fn successful(provider_message_id: impl Into<String>) -> Self {
        Self {
            result: Ok(provider_message_id.into()),
        }
    }

    pub fn failing(error: impl Into<String>) -> Self {
        Self {
            result: Err(error.into()),
        }
    }

    fn deliver(&self, _delivery: &OutboundDeliveryRecord) -> Result<String, String> {
        self.result.clone()
    }
}

#[derive(Debug, Clone)]
pub struct FakeOutboundDeliveryExecutor<S> {
    store: S,
    sink: FakeOutboundDeliverySink,
    retry_policy: OutboundRetryPolicy,
}

impl<S> FakeOutboundDeliveryExecutor<S>
where
    S: OutboundDeliveryStore,
{
    pub fn new(
        store: S,
        sink: FakeOutboundDeliverySink,
        retry_policy: OutboundRetryPolicy,
    ) -> Self {
        Self {
            store,
            sink,
            retry_policy,
        }
    }

    pub async fn dispatch_one(
        &self,
        delivery_id: &str,
    ) -> Result<OutboundDeliveryRecord, RuntimeError> {
        let mut delivery = self
            .store
            .outbound_delivery(delivery_id)
            .await?
            .ok_or_else(|| {
                RuntimeError::Store(format!("delivery `{delivery_id}` is not defined"))
            })?;
        match self.sink.deliver(&delivery) {
            Ok(provider_message_id) => delivery.mark_sent(Some(provider_message_id)),
            Err(error) => self.retry_policy.record_failure(&mut delivery, error)?,
        }
        self.store.put_outbound_delivery(delivery.clone()).await?;
        Ok(delivery)
    }
}

pub async fn enqueue_outbound_response<S>(
    store: &S,
    event: &RuntimeEvent,
    channel_origin: Option<ChannelContinuationIdentity>,
) -> Result<OutboundDeliveryRecord, RuntimeError>
where
    S: OutboundDeliveryStore,
{
    let RuntimeEvent::OutboundResponse {
        session_id,
        agent_id,
        text,
    } = event;
    let delivery = OutboundDeliveryRecord::queued(
        new_record_id(),
        session_id.clone(),
        channel_origin,
        text.clone(),
        Some(format!("runtime:{session_id}:{agent_id}")),
    );
    store.put_outbound_delivery(delivery.clone()).await?;
    Ok(delivery)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeInspection {
    pub session_id: String,
    pub trace: RuntimeTrace,
    pub authorization_audits: Vec<AuthorizationAuditRecord>,
    pub outbound_deliveries: Vec<OutboundDeliveryRecord>,
}

pub async fn inspect_runtime_session<S>(
    store: &S,
    session_id: &str,
) -> Result<RuntimeInspection, RuntimeError>
where
    S: RuntimeStore + AuthorizationAuditStore + OutboundDeliveryStore,
{
    Ok(RuntimeInspection {
        session_id: session_id.to_string(),
        trace: replay_session_trace(store, session_id).await?,
        authorization_audits: store.authorization_audits_for_session(session_id).await?,
        outbound_deliveries: store
            .outbound_deliveries_for_session(session_id, None)
            .await?,
    })
}

pub async fn append_inspection_authorization_audit<S>(
    store: &S,
    record: AuthorizationAuditRecord,
) -> Result<(), RuntimeError>
where
    S: AuthorizationAuditStore,
{
    store.append_authorization_audit(record).await
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryAuthorizationAuditStore {
    inner: Arc<Mutex<Vec<AuthorizationAuditRecord>>>,
}

#[async_trait]
impl AuthorizationAuditStore for InMemoryAuthorizationAuditStore {
    async fn append_authorization_audit(
        &self,
        record: AuthorizationAuditRecord,
    ) -> Result<(), RuntimeError> {
        self.inner
            .lock()
            .map_err(|_| RuntimeError::Store("in-memory audit store lock poisoned".to_string()))?
            .push(record);
        Ok(())
    }

    async fn list_authorization_audits(
        &self,
    ) -> Result<Vec<AuthorizationAuditRecord>, RuntimeError> {
        let mut records = self
            .inner
            .lock()
            .map_err(|_| RuntimeError::Store("in-memory audit store lock poisoned".to_string()))?
            .clone();
        records.sort_by_key(|record| record.sequence);
        Ok(records)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuthorizationContext {
    pub session_id: Option<String>,
    pub channel_origin: Option<ChannelContinuationIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuthorizationRule {
    pub tool_name: String,
    pub decision: ToolPermissionDecision,
    pub channel_kind: Option<ChannelKind>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
}

impl ToolAuthorizationRule {
    pub fn for_tool(tool_name: impl Into<String>, decision: ToolPermissionDecision) -> Self {
        Self {
            tool_name: tool_name.into(),
            decision,
            channel_kind: None,
            user_id: None,
            session_id: None,
        }
    }

    pub fn with_channel_kind(mut self, channel_kind: ChannelKind) -> Self {
        self.channel_kind = Some(channel_kind);
        self
    }

    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    fn matches(&self, tool_name: &str, context: &ToolAuthorizationContext) -> bool {
        if self.tool_name != tool_name {
            return false;
        }
        if let Some(expected) = &self.channel_kind {
            if context
                .channel_origin
                .as_ref()
                .map(|origin| &origin.provider)
                != Some(expected)
            {
                return false;
            }
        }
        if let Some(expected) = &self.user_id {
            if context
                .channel_origin
                .as_ref()
                .and_then(|origin| origin.user_id.as_ref())
                != Some(expected)
            {
                return false;
            }
        }
        if let Some(expected) = &self.session_id {
            if context.session_id.as_ref() != Some(expected) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct RuleBasedToolAuthorizationBoundary {
    rules: Vec<ToolAuthorizationRule>,
    default_decision: ToolPermissionDecision,
}

impl RuleBasedToolAuthorizationBoundary {
    pub fn new(
        rules: impl IntoIterator<Item = ToolAuthorizationRule>,
        default_decision: ToolPermissionDecision,
    ) -> Self {
        Self {
            rules: rules.into_iter().collect(),
            default_decision,
        }
    }

    pub fn default_deny(rules: impl IntoIterator<Item = ToolAuthorizationRule>) -> Self {
        Self::new(
            rules,
            ToolPermissionDecision::Deny {
                reason: "no matching authorization rule".to_string(),
            },
        )
    }

    pub async fn decision_for(
        &self,
        tool_name: &str,
        context: ToolAuthorizationContext,
    ) -> ToolPermissionDecision {
        self.rules
            .iter()
            .find(|rule| rule.matches(tool_name, &context))
            .map(|rule| rule.decision.clone())
            .unwrap_or_else(|| self.default_decision.clone())
    }
}

#[async_trait]
impl ToolAuthorizationBoundary for RuleBasedToolAuthorizationBoundary {
    async fn authorize(&self, request: ToolAuthorizationRequest) -> ToolPermissionDecision {
        self.decision_for(
            &request.tool_name,
            ToolAuthorizationContext {
                session_id: request.session_id,
                channel_origin: request.channel_origin,
            },
        )
        .await
    }
}

fn permission_decision_reason(decision: &ToolPermissionDecision) -> Option<String> {
    match decision {
        ToolPermissionDecision::Allow => None,
        ToolPermissionDecision::Deny { reason }
        | ToolPermissionDecision::RequireApproval { reason } => Some(reason.clone()),
    }
}

pub struct SecureToolExecutor<E, B> {
    inner: E,
    boundary: B,
    session_id: Option<String>,
    channel_origin: Option<ChannelContinuationIdentity>,
}

impl<E, B> SecureToolExecutor<E, B> {
    pub fn new(inner: E, boundary: B) -> Self {
        Self {
            inner,
            boundary,
            session_id: None,
            channel_origin: None,
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn with_channel_origin(mut self, origin: ChannelContinuationIdentity) -> Self {
        self.channel_origin = Some(origin);
        self
    }
}

#[async_trait]
impl<E, B> ToolExecutor for SecureToolExecutor<E, B>
where
    E: ToolExecutor,
    B: ToolAuthorizationBoundary,
{
    async fn execute(&self, call: ToolCall) -> Result<ToolResult, RuntimeError> {
        let request = ToolAuthorizationRequest {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            arguments: call.arguments.clone(),
            session_id: self.session_id.clone(),
            channel_origin: self.channel_origin.clone(),
        };

        match self.boundary.authorize(request).await {
            ToolPermissionDecision::Allow => self.inner.execute(call).await,
            ToolPermissionDecision::Deny { reason } => Ok(ToolResult {
                call_id: call.id,
                tool_name: call.name,
                content: format!("tool authorization denied: {reason}"),
                is_error: true,
            }),
            ToolPermissionDecision::RequireApproval { reason } => Ok(ToolResult {
                call_id: call.id,
                tool_name: call.name,
                content: format!("tool authorization requires approval: {reason}"),
                is_error: true,
            }),
        }
    }
}

pub struct AuditedSecureToolExecutor<E, B, S> {
    inner: E,
    boundary: B,
    audit_store: S,
    session_id: Option<String>,
    channel_origin: Option<ChannelContinuationIdentity>,
}

impl<E, B, S> AuditedSecureToolExecutor<E, B, S> {
    pub fn new(inner: E, boundary: B, audit_store: S) -> Self {
        Self {
            inner,
            boundary,
            audit_store,
            session_id: None,
            channel_origin: None,
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn with_channel_origin(mut self, origin: ChannelContinuationIdentity) -> Self {
        self.channel_origin = Some(origin);
        self
    }
}

#[async_trait]
impl<E, B, S> ToolExecutor for AuditedSecureToolExecutor<E, B, S>
where
    E: ToolExecutor,
    B: ToolAuthorizationBoundary,
    S: AuthorizationAuditStore,
{
    async fn execute(&self, call: ToolCall) -> Result<ToolResult, RuntimeError> {
        let request = ToolAuthorizationRequest {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            arguments: call.arguments.clone(),
            session_id: self.session_id.clone(),
            channel_origin: self.channel_origin.clone(),
        };
        let decision = self.boundary.authorize(request.clone()).await;
        let sequence = self.audit_store.list_authorization_audits().await?.len() as u64 + 1;
        self.audit_store
            .append_authorization_audit(AuthorizationAuditRecord::new(
                sequence,
                decision.clone(),
                &request,
            ))
            .await?;

        match decision {
            ToolPermissionDecision::Allow => self.inner.execute(call).await,
            ToolPermissionDecision::Deny { reason } => Ok(ToolResult {
                call_id: call.id,
                tool_name: call.name,
                content: format!("tool authorization denied: {reason}"),
                is_error: true,
            }),
            ToolPermissionDecision::RequireApproval { reason } => Ok(ToolResult {
                call_id: call.id,
                tool_name: call.name,
                content: format!("tool authorization requires approval: {reason}"),
                is_error: true,
            }),
        }
    }
}

#[async_trait]
pub trait RuntimeStore: Send + Sync + Clone + 'static {
    async fn append(&self, record: StoredTurnRecord) -> Result<(), RuntimeError>;
    async fn records(&self, session_id: &str) -> Result<Vec<StoredTurnRecord>, RuntimeError>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StoredTurnRecord {
    UserMessage {
        record_id: String,
        sequence: u64,
        session_id: String,
        agent_id: String,
        content: String,
    },
    AssistantToolCall {
        record_id: String,
        sequence: u64,
        session_id: String,
        agent_id: String,
        call_id: String,
        tool_name: String,
        arguments: serde_json::Value,
    },
    ToolResult {
        record_id: String,
        sequence: u64,
        session_id: String,
        agent_id: String,
        call_id: String,
        tool_name: String,
        content: String,
        is_error: bool,
    },
    AssistantMessage {
        record_id: String,
        sequence: u64,
        session_id: String,
        agent_id: String,
        content: String,
    },
}

impl StoredTurnRecord {
    pub fn record_id(&self) -> &str {
        match self {
            Self::UserMessage { record_id, .. }
            | Self::AssistantToolCall { record_id, .. }
            | Self::ToolResult { record_id, .. }
            | Self::AssistantMessage { record_id, .. } => record_id,
        }
    }

    pub fn sequence(&self) -> u64 {
        match self {
            Self::UserMessage { sequence, .. }
            | Self::AssistantToolCall { sequence, .. }
            | Self::ToolResult { sequence, .. }
            | Self::AssistantMessage { sequence, .. } => *sequence,
        }
    }

    pub fn session_id(&self) -> &str {
        match self {
            Self::UserMessage { session_id, .. }
            | Self::AssistantToolCall { session_id, .. }
            | Self::ToolResult { session_id, .. }
            | Self::AssistantMessage { session_id, .. } => session_id,
        }
    }

    pub fn agent_id(&self) -> &str {
        match self {
            Self::UserMessage { agent_id, .. }
            | Self::AssistantToolCall { agent_id, .. }
            | Self::ToolResult { agent_id, .. }
            | Self::AssistantMessage { agent_id, .. } => agent_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobDefinition {
    pub job_id: String,
    pub agent_id: String,
    /// Explicit continuation session for the job. When omitted, force-run
    /// creates a durable per-run session id.
    pub session_id: Option<String>,
    pub prompt: String,
    /// Opaque schedule text for future daemon scheduling. M2C only stores it
    /// and supports manual force-run.
    pub schedule_spec: Option<String>,
    pub enabled: bool,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobRunStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRunRecord {
    pub run_id: String,
    pub job_id: String,
    pub session_id: String,
    pub status: JobRunStatus,
    pub started_sequence: u64,
    pub completed_sequence: Option<u64>,
    pub output_summary: Option<String>,
    pub final_text: Option<String>,
    pub error: Option<String>,
    pub trace_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRunReplay {
    pub run: JobRunRecord,
    pub trace: RuntimeTrace,
}

#[async_trait]
pub trait DurableJobStore: RuntimeStore {
    async fn put_job_definition(&self, definition: JobDefinition) -> Result<(), RuntimeError>;
    async fn job_definition(&self, job_id: &str) -> Result<Option<JobDefinition>, RuntimeError>;
    async fn list_job_definitions(&self) -> Result<Vec<JobDefinition>, RuntimeError>;
    async fn put_job_run(&self, run: JobRunRecord) -> Result<(), RuntimeError>;
    async fn job_run(&self, run_id: &str) -> Result<Option<JobRunRecord>, RuntimeError>;
    async fn list_job_runs(&self, job_id: &str) -> Result<Vec<JobRunRecord>, RuntimeError>;
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryTurnStore {
    inner: Arc<Mutex<InMemoryTurnStoreInner>>,
}

#[derive(Debug, Default)]
struct InMemoryTurnStoreInner {
    records_by_session: HashMap<String, Vec<StoredTurnRecord>>,
}

#[async_trait]
impl RuntimeStore for InMemoryTurnStore {
    async fn append(&self, record: StoredTurnRecord) -> Result<(), RuntimeError> {
        let session_id = record.session_id().to_string();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| RuntimeError::Store("in-memory store lock poisoned".to_string()))?;
        inner
            .records_by_session
            .entry(session_id)
            .or_default()
            .push(record);
        Ok(())
    }

    async fn records(&self, session_id: &str) -> Result<Vec<StoredTurnRecord>, RuntimeError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| RuntimeError::Store("in-memory store lock poisoned".to_string()))?;
        Ok(inner
            .records_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_default())
    }
}

const RUNTIME_RECORDS_TABLE: redb::TableDefinition<u64, &[u8]> =
    redb::TableDefinition::new("runtime_records");
const JOB_DEFINITIONS_TABLE: redb::TableDefinition<&str, &[u8]> =
    redb::TableDefinition::new("job_definitions");
const JOB_RUNS_TABLE: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("job_runs");
const AUTHORIZATION_AUDITS_TABLE: redb::TableDefinition<u64, &[u8]> =
    redb::TableDefinition::new("authorization_audits");
const OUTBOUND_DELIVERIES_TABLE: redb::TableDefinition<&str, &[u8]> =
    redb::TableDefinition::new("outbound_deliveries");

#[derive(Debug, Clone)]
pub struct RedbTurnStore {
    db: Arc<Database>,
}

impl RedbTurnStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, RuntimeError> {
        let path = path.as_ref();
        let db = Database::create(path)
            .map_err(|error| RuntimeError::Store(format!("failed to open redb store: {error}")))?;

        let write_txn = db.begin_write().map_err(|error| {
            RuntimeError::Store(format!("failed to begin redb initialization: {error}"))
        })?;
        {
            write_txn
                .open_table(RUNTIME_RECORDS_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to open runtime records table: {error}"))
                })?;
            write_txn
                .open_table(JOB_DEFINITIONS_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to open job definitions table: {error}"))
                })?;
            write_txn.open_table(JOB_RUNS_TABLE).map_err(|error| {
                RuntimeError::Store(format!("failed to open job runs table: {error}"))
            })?;
            write_txn
                .open_table(AUTHORIZATION_AUDITS_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!(
                        "failed to open authorization audits table: {error}"
                    ))
                })?;
            write_txn
                .open_table(OUTBOUND_DELIVERIES_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!(
                        "failed to open outbound deliveries table: {error}"
                    ))
                })?;
        }
        write_txn.commit().map_err(|error| {
            RuntimeError::Store(format!("failed to commit redb initialization: {error}"))
        })?;

        Ok(Self { db: Arc::new(db) })
    }
}

#[async_trait]
impl RuntimeStore for RedbTurnStore {
    async fn append(&self, record: StoredTurnRecord) -> Result<(), RuntimeError> {
        let serialized = serde_json::to_vec(&record).map_err(|error| {
            RuntimeError::Store(format!("failed to serialize turn record: {error}"))
        })?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb write: {error}")))?;
        {
            let mut records_table =
                write_txn
                    .open_table(RUNTIME_RECORDS_TABLE)
                    .map_err(|error| {
                        RuntimeError::Store(format!(
                            "failed to open runtime records table: {error}"
                        ))
                    })?;
            let store_sequence = records_table
                .last()
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to read last record: {error}"))
                })?
                .map(|(key, _)| key.value())
                .unwrap_or(0)
                + 1;
            records_table
                .insert(store_sequence, serialized.as_slice())
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to insert record: {error}"))
                })?;
        }
        write_txn
            .commit()
            .map_err(|error| RuntimeError::Store(format!("failed to commit record: {error}")))?;
        Ok(())
    }

    async fn records(&self, session_id: &str) -> Result<Vec<StoredTurnRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let records_table = read_txn
            .open_table(RUNTIME_RECORDS_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!("failed to open runtime records table: {error}"))
            })?;
        let mut records = Vec::new();

        for entry in records_table.iter().map_err(|error| {
            RuntimeError::Store(format!("failed to iterate runtime records: {error}"))
        })? {
            let (_, data) = entry
                .map_err(|error| RuntimeError::Store(format!("failed to read record: {error}")))?;
            let record: StoredTurnRecord =
                serde_json::from_slice(data.value()).map_err(|error| {
                    RuntimeError::Store(format!("failed to deserialize turn record: {error}"))
                })?;
            if record.session_id() == session_id {
                records.push(record);
            }
        }

        records.sort_by_key(|record| record.sequence());
        Ok(records)
    }
}

#[async_trait]
impl AuthorizationAuditStore for RedbTurnStore {
    async fn append_authorization_audit(
        &self,
        record: AuthorizationAuditRecord,
    ) -> Result<(), RuntimeError> {
        let serialized = serde_json::to_vec(&record).map_err(|error| {
            RuntimeError::Store(format!("failed to serialize authorization audit: {error}"))
        })?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb write: {error}")))?;
        {
            let mut table = write_txn
                .open_table(AUTHORIZATION_AUDITS_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!(
                        "failed to open authorization audits table: {error}"
                    ))
                })?;
            let store_sequence = table
                .last()
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to read last authorization audit: {error}"))
                })?
                .map(|(key, _)| key.value())
                .unwrap_or(0)
                + 1;
            table
                .insert(store_sequence, serialized.as_slice())
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to insert authorization audit: {error}"))
                })?;
        }
        write_txn.commit().map_err(|error| {
            RuntimeError::Store(format!("failed to commit authorization audit: {error}"))
        })?;
        Ok(())
    }

    async fn list_authorization_audits(
        &self,
    ) -> Result<Vec<AuthorizationAuditRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn
            .open_table(AUTHORIZATION_AUDITS_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!(
                    "failed to open authorization audits table: {error}"
                ))
            })?;
        let mut records = Vec::new();
        for entry in table.iter().map_err(|error| {
            RuntimeError::Store(format!("failed to iterate authorization audits: {error}"))
        })? {
            let (_, data) = entry.map_err(|error| {
                RuntimeError::Store(format!("failed to read authorization audit: {error}"))
            })?;
            records.push(serde_json::from_slice(data.value()).map_err(|error| {
                RuntimeError::Store(format!(
                    "failed to deserialize authorization audit: {error}"
                ))
            })?);
        }
        records.sort_by_key(|record: &AuthorizationAuditRecord| record.sequence);
        Ok(records)
    }
}

#[async_trait]
impl OutboundDeliveryStore for RedbTurnStore {
    async fn put_outbound_delivery(
        &self,
        record: OutboundDeliveryRecord,
    ) -> Result<(), RuntimeError> {
        let serialized = serde_json::to_vec(&record).map_err(|error| {
            RuntimeError::Store(format!("failed to serialize outbound delivery: {error}"))
        })?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb write: {error}")))?;
        {
            let mut table = write_txn
                .open_table(OUTBOUND_DELIVERIES_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!(
                        "failed to open outbound deliveries table: {error}"
                    ))
                })?;
            table
                .insert(record.delivery_id.as_str(), serialized.as_slice())
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to insert outbound delivery: {error}"))
                })?;
        }
        write_txn.commit().map_err(|error| {
            RuntimeError::Store(format!("failed to commit outbound delivery: {error}"))
        })?;
        Ok(())
    }

    async fn outbound_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<Option<OutboundDeliveryRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn
            .open_table(OUTBOUND_DELIVERIES_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!("failed to open outbound deliveries table: {error}"))
            })?;
        let bytes = {
            let found = table.get(delivery_id).map_err(|error| {
                RuntimeError::Store(format!("failed to read outbound delivery: {error}"))
            })?;
            let bytes = found.map(|data| data.value().to_vec());
            bytes
        };
        bytes
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|error| {
                    RuntimeError::Store(format!("failed to deserialize outbound delivery: {error}"))
                })
            })
            .transpose()
    }

    async fn list_outbound_deliveries(&self) -> Result<Vec<OutboundDeliveryRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn
            .open_table(OUTBOUND_DELIVERIES_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!("failed to open outbound deliveries table: {error}"))
            })?;
        let mut records = Vec::new();
        for entry in table.iter().map_err(|error| {
            RuntimeError::Store(format!("failed to iterate outbound deliveries: {error}"))
        })? {
            let (_, data) = entry.map_err(|error| {
                RuntimeError::Store(format!("failed to read outbound delivery: {error}"))
            })?;
            records.push(serde_json::from_slice(data.value()).map_err(|error| {
                RuntimeError::Store(format!("failed to deserialize outbound delivery: {error}"))
            })?);
        }
        records.sort_by(|left: &OutboundDeliveryRecord, right| {
            left.delivery_id.cmp(&right.delivery_id)
        });
        Ok(records)
    }
}

#[async_trait]
impl DurableJobStore for RedbTurnStore {
    async fn put_job_definition(&self, definition: JobDefinition) -> Result<(), RuntimeError> {
        let serialized = serde_json::to_vec(&definition).map_err(|error| {
            RuntimeError::Store(format!("failed to serialize job definition: {error}"))
        })?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb write: {error}")))?;
        {
            let mut table = write_txn
                .open_table(JOB_DEFINITIONS_TABLE)
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to open job definitions table: {error}"))
                })?;
            table
                .insert(definition.job_id.as_str(), serialized.as_slice())
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to insert job definition: {error}"))
                })?;
        }
        write_txn.commit().map_err(|error| {
            RuntimeError::Store(format!("failed to commit job definition: {error}"))
        })?;
        Ok(())
    }

    async fn job_definition(&self, job_id: &str) -> Result<Option<JobDefinition>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn
            .open_table(JOB_DEFINITIONS_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!("failed to open job definitions table: {error}"))
            })?;
        let bytes = {
            let found = table.get(job_id).map_err(|error| {
                RuntimeError::Store(format!("failed to read job definition: {error}"))
            })?;
            let bytes = found.map(|data| data.value().to_vec());
            bytes
        };
        bytes
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|error| {
                    RuntimeError::Store(format!("failed to deserialize job definition: {error}"))
                })
            })
            .transpose()
    }

    async fn list_job_definitions(&self) -> Result<Vec<JobDefinition>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn
            .open_table(JOB_DEFINITIONS_TABLE)
            .map_err(|error| {
                RuntimeError::Store(format!("failed to open job definitions table: {error}"))
            })?;
        let mut definitions = Vec::new();
        for entry in table.iter().map_err(|error| {
            RuntimeError::Store(format!("failed to iterate job definitions: {error}"))
        })? {
            let (_, data) = entry.map_err(|error| {
                RuntimeError::Store(format!("failed to read job definition: {error}"))
            })?;
            definitions.push(serde_json::from_slice(data.value()).map_err(|error| {
                RuntimeError::Store(format!("failed to deserialize job definition: {error}"))
            })?);
        }
        definitions.sort_by(|left: &JobDefinition, right| left.job_id.cmp(&right.job_id));
        Ok(definitions)
    }

    async fn put_job_run(&self, run: JobRunRecord) -> Result<(), RuntimeError> {
        let serialized = serde_json::to_vec(&run).map_err(|error| {
            RuntimeError::Store(format!("failed to serialize job run: {error}"))
        })?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb write: {error}")))?;
        {
            let mut table = write_txn.open_table(JOB_RUNS_TABLE).map_err(|error| {
                RuntimeError::Store(format!("failed to open job runs table: {error}"))
            })?;
            table
                .insert(run.run_id.as_str(), serialized.as_slice())
                .map_err(|error| {
                    RuntimeError::Store(format!("failed to insert job run: {error}"))
                })?;
        }
        write_txn
            .commit()
            .map_err(|error| RuntimeError::Store(format!("failed to commit job run: {error}")))?;
        Ok(())
    }

    async fn job_run(&self, run_id: &str) -> Result<Option<JobRunRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn.open_table(JOB_RUNS_TABLE).map_err(|error| {
            RuntimeError::Store(format!("failed to open job runs table: {error}"))
        })?;
        let bytes = {
            let found = table
                .get(run_id)
                .map_err(|error| RuntimeError::Store(format!("failed to read job run: {error}")))?;
            let bytes = found.map(|data| data.value().to_vec());
            bytes
        };
        bytes
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|error| {
                    RuntimeError::Store(format!("failed to deserialize job run: {error}"))
                })
            })
            .transpose()
    }

    async fn list_job_runs(&self, job_id: &str) -> Result<Vec<JobRunRecord>, RuntimeError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|error| RuntimeError::Store(format!("failed to begin redb read: {error}")))?;
        let table = read_txn.open_table(JOB_RUNS_TABLE).map_err(|error| {
            RuntimeError::Store(format!("failed to open job runs table: {error}"))
        })?;
        let mut runs = Vec::new();
        for entry in table
            .iter()
            .map_err(|error| RuntimeError::Store(format!("failed to iterate job runs: {error}")))?
        {
            let (_, data) = entry
                .map_err(|error| RuntimeError::Store(format!("failed to read job run: {error}")))?;
            let run: JobRunRecord = serde_json::from_slice(data.value()).map_err(|error| {
                RuntimeError::Store(format!("failed to deserialize job run: {error}"))
            })?;
            if run.job_id == job_id {
                runs.push(run);
            }
        }
        runs.sort_by_key(|run| run.started_sequence);
        Ok(runs)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeTrace {
    pub session_id: String,
    pub agent_id: String,
    pub records: Vec<StoredTurnRecord>,
    pub outbound_events: Vec<RuntimeEvent>,
}

pub async fn replay_session_trace<S>(
    store: &S,
    session_id: &str,
) -> Result<RuntimeTrace, RuntimeError>
where
    S: RuntimeStore,
{
    let records = store.records(session_id).await?;
    let agent_id = records
        .first()
        .map(|record| record.agent_id().to_string())
        .unwrap_or_default();
    Ok(build_trace(session_id, agent_id, records))
}

pub async fn replay_agent_session_trace<S>(
    store: &S,
    session_id: &str,
    agent_id: &str,
) -> Result<RuntimeTrace, RuntimeError>
where
    S: RuntimeStore,
{
    let records = store
        .records(session_id)
        .await?
        .into_iter()
        .filter(|record| record.agent_id() == agent_id)
        .collect();
    Ok(build_trace(session_id, agent_id.to_string(), records))
}

fn build_trace(session_id: &str, agent_id: String, records: Vec<StoredTurnRecord>) -> RuntimeTrace {
    let outbound_events = records
        .iter()
        .filter_map(|record| match record {
            StoredTurnRecord::AssistantMessage {
                session_id,
                agent_id,
                content,
                ..
            } => Some(RuntimeEvent::OutboundResponse {
                session_id: session_id.clone(),
                agent_id: agent_id.clone(),
                text: content.clone(),
            }),
            _ => None,
        })
        .collect();

    RuntimeTrace {
        session_id: session_id.to_string(),
        agent_id,
        records,
        outbound_events,
    }
}

pub struct AgentRuntime<P, S> {
    provider: P,
    store: S,
    tools: HashMap<String, Arc<dyn ToolExecutor>>,
    config: RuntimeConfig,
}

impl<P, S> AgentRuntime<P, S>
where
    P: AgentProvider,
    S: RuntimeStore,
{
    pub fn new(provider: P, store: S, config: RuntimeConfig) -> Self {
        Self {
            provider,
            store,
            tools: HashMap::new(),
            config,
        }
    }

    pub fn with_tool(mut self, name: impl Into<String>, tool: impl ToolExecutor) -> Self {
        self.tools.insert(name.into(), Arc::new(tool));
        self
    }

    pub async fn run_turn(&self, input: TurnInput) -> Result<TurnOutput, RuntimeError> {
        let mut sequence = self.next_sequence(&input.session_id).await?;
        self.store
            .append(StoredTurnRecord::UserMessage {
                record_id: new_record_id(),
                sequence,
                session_id: input.session_id.clone(),
                agent_id: input.agent_id.clone(),
                content: input.user_message.clone(),
            })
            .await?;
        sequence += 1;

        let messages = vec![ContextMessage {
            role: "user".to_string(),
            content: input.user_message.clone(),
        }];
        let mut tool_results = Vec::new();

        for _ in 0..self.config.max_tool_iterations {
            let response = self
                .provider
                .complete(ProviderRequest {
                    session_id: input.session_id.clone(),
                    agent_id: input.agent_id.clone(),
                    messages: messages.clone(),
                    tool_results: tool_results.clone(),
                })
                .await?;

            if let Some(final_text) = response.final_text {
                self.store
                    .append(StoredTurnRecord::AssistantMessage {
                        record_id: new_record_id(),
                        sequence,
                        session_id: input.session_id.clone(),
                        agent_id: input.agent_id.clone(),
                        content: final_text.clone(),
                    })
                    .await?;

                let event = RuntimeEvent::OutboundResponse {
                    session_id: input.session_id.clone(),
                    agent_id: input.agent_id.clone(),
                    text: final_text.clone(),
                };
                return Ok(TurnOutput {
                    session_id: input.session_id,
                    agent_id: input.agent_id,
                    final_text,
                    events: vec![event],
                    tool_results,
                });
            }

            for call in response.tool_calls {
                self.store
                    .append(StoredTurnRecord::AssistantToolCall {
                        record_id: new_record_id(),
                        sequence,
                        session_id: input.session_id.clone(),
                        agent_id: input.agent_id.clone(),
                        call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    })
                    .await?;
                sequence += 1;

                let result = self.execute_tool(call).await;
                self.store
                    .append(StoredTurnRecord::ToolResult {
                        record_id: new_record_id(),
                        sequence,
                        session_id: input.session_id.clone(),
                        agent_id: input.agent_id.clone(),
                        call_id: result.call_id.clone(),
                        tool_name: result.tool_name.clone(),
                        content: result.content.clone(),
                        is_error: result.is_error,
                    })
                    .await?;
                sequence += 1;
                tool_results.push(result);
            }
        }

        Err(RuntimeError::IterationLimit(
            self.config.max_tool_iterations,
        ))
    }

    pub async fn run_channel_turn(
        &self,
        input: ChannelTurnInput,
    ) -> Result<TurnOutput, RuntimeError> {
        self.run_turn(TurnInput {
            session_id: input.origin.session_id(),
            agent_id: input.agent_id,
            user_message: input.user_message,
        })
        .await
    }

    async fn execute_tool(&self, call: ToolCall) -> ToolResult {
        let call_id = call.id.clone();
        let tool_name = call.name.clone();
        let Some(tool) = self.tools.get(&call.name) else {
            return ToolResult {
                call_id,
                tool_name: tool_name.clone(),
                content: RuntimeError::ToolNotRegistered(tool_name).to_string(),
                is_error: true,
            };
        };

        match tool.execute(call).await {
            Ok(result) => result,
            Err(RuntimeError::Tool { message, .. }) => ToolResult {
                call_id,
                tool_name,
                content: message,
                is_error: true,
            },
            Err(error) => ToolResult {
                call_id,
                tool_name,
                content: error.to_string(),
                is_error: true,
            },
        }
    }

    async fn next_sequence(&self, session_id: &str) -> Result<u64, RuntimeError> {
        Ok(self.store.records(session_id).await?.len() as u64 + 1)
    }
}

pub struct ForceRunJobExecutor<P, S> {
    runtime: AgentRuntime<P, S>,
    store: S,
}

impl<P, S> ForceRunJobExecutor<P, S>
where
    P: AgentProvider,
    S: DurableJobStore,
{
    pub fn new(runtime: AgentRuntime<P, S>, store: S) -> Self {
        Self { runtime, store }
    }

    pub async fn force_run_job(&self, job_id: &str) -> Result<JobRunRecord, RuntimeError> {
        let definition = self
            .store
            .job_definition(job_id)
            .await?
            .ok_or_else(|| RuntimeError::Store(format!("job `{job_id}` is not defined")))?;

        if !definition.enabled {
            return Err(RuntimeError::Store(format!("job `{job_id}` is disabled")));
        }

        let run_id = new_record_id();
        let session_id = definition
            .session_id
            .clone()
            .unwrap_or_else(|| format!("job:{}:run:{}", definition.job_id, run_id));
        let started_sequence = self.store.records(&session_id).await?.len() as u64 + 1;
        let mut run = JobRunRecord {
            run_id,
            job_id: definition.job_id.clone(),
            session_id: session_id.clone(),
            status: JobRunStatus::Queued,
            started_sequence,
            completed_sequence: None,
            output_summary: None,
            final_text: None,
            error: None,
            trace_session_id: session_id.clone(),
        };
        self.store.put_job_run(run.clone()).await?;

        run.status = JobRunStatus::Running;
        self.store.put_job_run(run.clone()).await?;

        let result = self
            .runtime
            .run_turn(TurnInput {
                session_id: session_id.clone(),
                agent_id: definition.agent_id,
                user_message: definition.prompt,
            })
            .await;

        run.completed_sequence = Some(self.store.records(&session_id).await?.len() as u64);
        match result {
            Ok(output) => {
                run.status = JobRunStatus::Succeeded;
                run.output_summary = Some(output.final_text.clone());
                run.final_text = Some(output.final_text);
                run.error = None;
            }
            Err(error) => {
                run.status = JobRunStatus::Failed;
                run.output_summary = None;
                run.final_text = None;
                run.error = Some(error.to_string());
            }
        }
        self.store.put_job_run(run.clone()).await?;

        Ok(run)
    }
}

pub async fn replay_job_run<S>(store: &S, run_id: &str) -> Result<JobRunReplay, RuntimeError>
where
    S: DurableJobStore,
{
    let run = store
        .job_run(run_id)
        .await?
        .ok_or_else(|| RuntimeError::Store(format!("job run `{run_id}` is not defined")))?;
    let trace = replay_session_trace(store, &run.trace_session_id).await?;
    Ok(JobRunReplay { run, trace })
}

fn new_record_id() -> String {
    ulid::Ulid::generate().to_string()
}

/// Boundary adapters that let the runtime spine talk to Seidrum's existing
/// provider-router and tool-dispatch request/reply shapes without coupling the
/// runtime to concrete plugin processes or durable infrastructure.
pub mod boundaries {
    use async_trait::async_trait;
    use seidrum_common::events::{
        LlmCallConfig, LlmResponse, ToolCallRequest, ToolCallResponse, UnifiedLlmRequest,
        UnifiedMessage, UnifiedToolResult,
    };

    use crate::{
        AgentProvider, ProviderRequest, ProviderResponse, RuntimeError, ToolCall, ToolExecutor,
        ToolResult,
    };

    /// Async boundary for a provider-router shaped request/reply endpoint.
    #[async_trait]
    pub trait LlmRouterBoundary: Send + Sync + Clone + 'static {
        async fn complete_unified(&self, request: UnifiedLlmRequest)
            -> Result<LlmResponse, String>;
    }

    /// AgentProvider adapter for boundaries that accept UnifiedLlmRequest and
    /// return LlmResponse, matching the existing llm-router/provider contract.
    #[derive(Debug, Clone)]
    pub struct LlmRouterProvider<B> {
        boundary: B,
    }

    impl<B> LlmRouterProvider<B> {
        pub fn new(boundary: B) -> Self {
            Self { boundary }
        }
    }

    #[async_trait]
    impl<B> AgentProvider for LlmRouterProvider<B>
    where
        B: LlmRouterBoundary,
    {
        async fn complete(
            &self,
            request: ProviderRequest,
        ) -> Result<ProviderResponse, RuntimeError> {
            let response = self
                .boundary
                .complete_unified(provider_request_to_unified_llm_request(request))
                .await
                .map_err(|error| {
                    RuntimeError::Provider(format!("llm router boundary failed: {error}"))
                })?;

            ProviderResponse::try_from(response)
        }
    }

    /// Async boundary for a tool-dispatcher shaped request/reply endpoint.
    #[async_trait]
    pub trait ToolDispatchBoundary: Send + Sync + 'static {
        async fn call_tool(&self, request: ToolCallRequest) -> Result<ToolCallResponse, String>;
    }

    /// ToolExecutor adapter for boundaries that accept ToolCallRequest and
    /// return ToolCallResponse, matching the existing tool-dispatcher contract.
    #[derive(Debug, Clone)]
    pub struct ToolDispatchExecutor<B> {
        boundary: B,
    }

    impl<B> ToolDispatchExecutor<B> {
        pub fn new(boundary: B) -> Self {
            Self { boundary }
        }
    }

    #[async_trait]
    impl<B> ToolExecutor for ToolDispatchExecutor<B>
    where
        B: ToolDispatchBoundary,
    {
        async fn execute(&self, call: ToolCall) -> Result<ToolResult, RuntimeError> {
            let tool_name = call.name.clone();
            let call_id = call.id.clone();
            let response = self
                .boundary
                .call_tool(tool_call_to_dispatch_request(call))
                .await
                .map_err(|error| RuntimeError::Tool {
                    tool_name: tool_name.clone(),
                    message: format!("tool dispatch boundary failed: {error}"),
                })?;

            Ok(tool_dispatch_response_to_tool_result(
                call_id, tool_name, response,
            ))
        }
    }

    pub fn provider_request_to_unified_llm_request(request: ProviderRequest) -> UnifiedLlmRequest {
        let mut messages: Vec<UnifiedMessage> = request
            .messages
            .into_iter()
            .map(|message| UnifiedMessage {
                role: message.role,
                content: Some(message.content),
                tool_calls: None,
                tool_results: None,
            })
            .collect();

        messages.extend(
            request
                .tool_results
                .into_iter()
                .map(|result| UnifiedMessage {
                    role: "tool".to_string(),
                    content: Some(result.content.clone()),
                    tool_calls: None,
                    tool_results: Some(vec![UnifiedToolResult {
                        tool_call_id: result.call_id,
                        content: result.content,
                        is_error: result.is_error,
                    }]),
                }),
        );

        UnifiedLlmRequest {
            agent_id: request.agent_id,
            messages,
            system_prompt: None,
            tools: Vec::new(),
            config: LlmCallConfig {
                temperature: None,
                max_tokens: None,
                top_p: None,
            },
            routing_strategy: "runtime-boundary".to_string(),
            model_preferences: Vec::new(),
            correlation_id: Some(request.session_id),
            scope: None,
            user_id: None,
        }
    }

    pub fn tool_call_to_dispatch_request(call: ToolCall) -> ToolCallRequest {
        ToolCallRequest {
            tool_id: call.name,
            plugin_id: String::new(),
            arguments: call.arguments,
            correlation_id: Some(call.id),
        }
    }

    fn tool_dispatch_response_to_tool_result(
        call_id: String,
        tool_name: String,
        response: ToolCallResponse,
    ) -> ToolResult {
        ToolResult {
            call_id,
            tool_name,
            content: result_content_to_string(response.result),
            is_error: response.is_error,
        }
    }

    fn result_content_to_string(value: serde_json::Value) -> String {
        match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        }
    }

    impl TryFrom<LlmResponse> for ProviderResponse {
        type Error = RuntimeError;

        fn try_from(response: LlmResponse) -> Result<Self, Self::Error> {
            let tool_calls = response
                .tool_calls
                .unwrap_or_default()
                .into_iter()
                .map(|call| {
                    let arguments = serde_json::from_str(&call.arguments).map_err(|error| {
                        RuntimeError::Provider(format!(
                            "invalid tool arguments for call `{}`: {error}",
                            call.id
                        ))
                    })?;

                    Ok(ToolCall {
                        id: call.id,
                        name: call.function_name,
                        arguments,
                    })
                })
                .collect::<Result<Vec<_>, RuntimeError>>()?;

            Ok(ProviderResponse {
                final_text: response.content,
                tool_calls,
            })
        }
    }
}
