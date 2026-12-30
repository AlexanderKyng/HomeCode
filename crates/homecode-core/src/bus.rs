use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::ir::{Message, Part, Session, SessionStatus, TodoItem};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "properties")]
pub enum BusEvent {
    #[serde(rename = "server.connected")]
    ServerConnected {},
    #[serde(rename = "server.heartbeat")]
    ServerHeartbeat {},
    #[serde(rename = "session.updated")]
    SessionUpdated { info: Box<Session> },
    #[serde(rename = "session.deleted")]
    SessionDeleted {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    #[serde(rename = "session.status")]
    SessionStatus {
        #[serde(rename = "sessionID")]
        session_id: String,
        status: SessionStatus,
    },
    #[serde(rename = "session.idle")]
    SessionIdle {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    #[serde(rename = "background_task.started")]
    BackgroundTaskStarted {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "taskID")]
        task_id: String,
        description: String,
    },
    #[serde(rename = "background_task.completed")]
    BackgroundTaskCompleted {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "taskID")]
        task_id: String,
        description: String,
        output_path: String,
        output_tail: String,
        exit_code: Option<i32>,
    },
    #[serde(rename = "session.error")]
    SessionError {
        #[serde(rename = "sessionID")]
        session_id: String,
        error: String,
    },
    #[serde(rename = "message.updated")]
    MessageUpdated { info: Box<Message> },
    #[serde(rename = "message.part.updated")]
    PartUpdated { part: Box<Part> },
    #[serde(rename = "message.part.delta")]
    PartDelta {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "messageID")]
        message_id: String,
        #[serde(rename = "partID")]
        part_id: String,
        field: String,
        delta: String,
    },
    #[serde(rename = "permission.asked")]
    PermissionAsked {
        id: String,
        #[serde(rename = "sessionID")]
        session_id: String,
        permission: String,
        patterns: Vec<String>,
        metadata: Value,
        always: Vec<String>,
    },
    #[serde(rename = "permission.replied")]
    PermissionReplied {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "requestID")]
        request_id: String,
        reply: String,
    },
    #[serde(rename = "question.asked")]
    QuestionAsked {
        id: String,
        #[serde(rename = "sessionID")]
        session_id: String,
        questions: Value,
    },
    #[serde(rename = "question.replied")]
    QuestionReplied {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "requestID")]
        request_id: String,
        answers: Value,
    },
    #[serde(rename = "question.rejected")]
    QuestionRejected {
        #[serde(rename = "sessionID")]
        session_id: String,
        #[serde(rename = "requestID")]
        request_id: String,
    },
    #[serde(rename = "todo.updated")]
    TodoUpdated {
        #[serde(rename = "sessionID")]
        session_id: String,
        todos: Vec<TodoItem>,
    },
    #[serde(rename = "file.edited")]
    FileEdited { file: String },
    #[serde(rename = "vcs.branch.updated")]
    VcsBranchUpdated { branch: Option<String> },
}

#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<BusEvent>,
}

impl Bus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(64));
        Self { tx }
    }

    pub fn publish(&self, event: BusEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new(2048)
    }
}
