//! Conversation route projection used before a Local or Official dispatch.
//!
//! Four fields only: conversation identity, route, parsed model selection and
//! the child subagent kind. Route/model change only through a later target
//! dispatch; the switch coordinator changes models without adding state.

use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{model::ModelSelection, store::Store, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Local,
    Official,
}

impl RouteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Official => "official",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "local" => Ok(Self::Local),
            "official" => Ok(Self::Official),
            other => Err(crate::Error::Store(format!(
                "unknown conversation route '{other}'"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationRoute {
    pub conversation_id: String,
    pub route: RouteKind,
    pub model_selection: ModelSelection,
    pub subagent_kind: Option<String>,
}

impl Store {
    pub async fn conversation_route(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ConversationRoute>> {
        let row = sqlx::query(
            "SELECT conversation_id, route, model_selection, subagent_kind
             FROM conversation_routes WHERE conversation_id = ?",
        )
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(row_route).transpose()
    }

    /// Claims the route before dispatch. An existing row wins and is returned
    /// unchanged; the caller decides whether the model may continue.
    pub async fn claim_conversation_route(
        &self,
        route: &ConversationRoute,
    ) -> Result<ConversationRoute> {
        let selection = serde_json::to_string(&route.model_selection)?;
        sqlx::query(
            "INSERT OR IGNORE INTO conversation_routes(
                conversation_id, route, model_selection, subagent_kind
             ) VALUES (?, ?, ?, ?)",
        )
        .bind(&route.conversation_id)
        .bind(route.route.as_str())
        .bind(&selection)
        .bind(&route.subagent_kind)
        .execute(&self.pool)
        .await?;
        self.conversation_route(&route.conversation_id)
            .await?
            .ok_or_else(|| crate::Error::Store("conversation route claim disappeared".into()))
    }

    /// Publishes a new route after a successful target dispatch (model switch).
    pub async fn replace_conversation_route(&self, route: &ConversationRoute) -> Result<()> {
        let selection = serde_json::to_string(&route.model_selection)?;
        sqlx::query(
            "UPDATE conversation_routes
             SET route = ?, model_selection = ?, subagent_kind = COALESCE(subagent_kind, ?)
             WHERE conversation_id = ?",
        )
        .bind(route.route.as_str())
        .bind(&selection)
        .bind(&route.subagent_kind)
        .bind(&route.conversation_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn row_route(row: sqlx::sqlite::SqliteRow) -> Result<ConversationRoute> {
    let selection: String = row.try_get("model_selection")?;
    Ok(ConversationRoute {
        conversation_id: row.try_get("conversation_id")?,
        route: RouteKind::parse(row.try_get::<String, _>("route")?.as_str())?,
        model_selection: serde_json::from_str(&selection).map_err(|error| {
            crate::Error::Store(format!("invalid saved model selection: {error}"))
        })?,
        subagent_kind: row.try_get("subagent_kind")?,
    })
}

#[cfg(test)]
#[path = "../tests/unit/store/conversation_routes.rs"]
mod tests;
