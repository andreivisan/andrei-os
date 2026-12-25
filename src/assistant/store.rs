//! Conversations, in their own database (`Config::chat_db_path`).

use serde::Serialize;
use serde_json::json;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqlitePool};

use super::provider::{Msg, Role, ToolCall};
use super::tools::{Outcome, Undo};
use crate::service::missing;
use crate::text::truncate_words;
use crate::time::now_iso;

#[derive(Debug, Clone, Serialize)]
pub struct Conversation {
    pub id: i64,
    pub title: String,
}

/// A tool call as shown in the conversation.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub id: i64,
    pub label: String,
    pub ok: bool,
    pub href: Option<String>,
    /// It changed something, so the page behind may be out of date.
    pub changed: bool,
    pub undone: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Item {
    User { text: String },
    Html { html: String },
    Tool(Step),
}

#[derive(Default)]
pub struct NewMessage<'a> {
    role: &'static str,
    content: &'a str,
    context: Option<&'a str>,
    tool_calls: Option<String>,
}

impl<'a> NewMessage<'a> {
    pub fn user(content: &'a str, context: Option<&'a str>) -> Self {
        Self {
            role: "user",
            content,
            context,
            tool_calls: None,
        }
    }
    pub fn assistant(content: &'a str, calls: &[ToolCall]) -> Self {
        Self {
            role: "assistant",
            content,
            context: None,
            tool_calls: (!calls.is_empty()).then(|| json!(calls).to_string()),
        }
    }
}

/// The given conversation, or a new one named after its first message.
pub async fn open(
    pool: &SqlitePool,
    id: Option<i64>,
    message: &str,
) -> anyhow::Result<Conversation> {
    if let Some(id) = id {
        let title = sqlx::query_scalar(
            "UPDATE conversations SET updated_at = ? WHERE id = ? RETURNING title",
        )
        .bind(now_iso())
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| missing("conversation"))?;
        return Ok(Conversation { id, title });
    }
    let first_line = message.trim().lines().next().unwrap_or("New chat");
    let title = truncate_words(first_line, 60);
    let id = sqlx::query_scalar("INSERT INTO conversations (title) VALUES (?) RETURNING id")
        .bind(&title)
        .fetch_one(pool)
        .await?;
    Ok(Conversation { id, title })
}

pub async fn recent(pool: &SqlitePool) -> anyhow::Result<Vec<Conversation>> {
    let rows = sqlx::query(
        "SELECT id, title FROM conversations ORDER BY updated_at DESC, id DESC LIMIT 50",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Conversation {
            id: r.get("id"),
            title: r.get("title"),
        })
        .collect())
}

pub async fn delete(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM conversations WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("conversation"))
    } else {
        Ok(())
    }
}

pub async fn add(pool: &SqlitePool, conv: i64, m: NewMessage<'_>) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO messages (conversation_id, role, content, context, tool_calls) VALUES (?,?,?,?,?)")
        .bind(conv)
        .bind(m.role)
        .bind(m.content)
        .bind(m.context)
        .bind(m.tool_calls)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record what a tool did. Returns the text for the model and the step to show.
pub async fn add_step(
    pool: &SqlitePool,
    conv: i64,
    call: &ToolCall,
    outcome: Result<Outcome, String>,
) -> anyhow::Result<(String, Step)> {
    let ok = outcome.is_ok();
    let (content, label, href, undo) = match outcome {
        Ok(o) => (o.result.to_string(), o.label, o.href, o.undo),
        Err(e) => (
            json!({ "error": e }).to_string(),
            format!("{}: {e}", call.name.replace('_', " ")),
            None,
            None,
        ),
    };
    let changed = undo.is_some();
    let id = sqlx::query_scalar(
        "INSERT INTO messages (conversation_id, role, content, tool_call_id, tool_name, label, href, undo)
         VALUES (?, 'tool', ?,?,?,?,?,?) RETURNING id",
    )
    .bind(conv)
    .bind(&content)
    .bind(&call.id)
    .bind(&call.name)
    .bind(&label)
    .bind(&href)
    .bind(undo.map(|u| json!(u).to_string()))
    .fetch_one(pool)
    .await?;
    Ok((
        content,
        Step {
            id,
            label,
            ok,
            href,
            changed,
            undone: false,
        },
    ))
}

async fn messages(pool: &SqlitePool, conv: i64) -> anyhow::Result<Vec<SqliteRow>> {
    Ok(
        sqlx::query("SELECT * FROM messages WHERE conversation_id = ? ORDER BY id")
            .bind(conv)
            .fetch_all(pool)
            .await?,
    )
}

/// The conversation as the model sees it: the latest whole turns (a question
/// with everything that followed) that fit into `budget` characters.
pub async fn history(pool: &SqlitePool, conv: i64, budget: usize) -> anyhow::Result<Vec<Msg>> {
    let mut turns: Vec<Vec<Msg>> = vec![];
    for r in messages(pool, conv).await? {
        let content: String = r.get("content");
        let undone = r.get::<i64, _>("undone") != 0;
        let msg = match r.get::<String, _>("role").as_str() {
            "user" => {
                turns.push(vec![]);
                let page = r
                    .get::<Option<String>, _>("context")
                    .map(|page| format!("Open page: {page} "))
                    .unwrap_or_default();
                // Said here as well: models copy the language of the question,
                // whatever their instructions say.
                Msg::new(
                    Role::User,
                    format!("{content}\n\n({page}Answer in English.)"),
                )
            }
            "tool" => Msg {
                answers: Some((r.get("tool_call_id"), r.get("tool_name"))),
                ..Msg::new(
                    Role::Tool,
                    if undone {
                        format!("{content}\n(Andrei has since undone this.)")
                    } else {
                        content
                    },
                )
            },
            _ => Msg {
                tool_calls: r
                    .get::<Option<String>, _>("tool_calls")
                    .and_then(|c| serde_json::from_str(&c).ok())
                    .unwrap_or_default(),
                ..Msg::new(Role::Assistant, content)
            },
        };
        if let Some(turn) = turns.last_mut() {
            turn.push(msg);
        }
    }
    let mut left = budget;
    let mut from = turns.len().saturating_sub(1); // the new question always goes
    for (i, turn) in turns.iter().enumerate().rev() {
        let size: usize = turn.iter().map(|m| m.content.len()).sum();
        if size > left {
            break;
        }
        left -= size;
        from = i;
    }
    Ok(turns.drain(from..).flatten().collect())
}

/// The conversation as the person sees it.
pub async fn items(
    pool: &SqlitePool,
    conv: i64,
    html: impl Fn(&str) -> String,
) -> anyhow::Result<Vec<Item>> {
    Ok(messages(pool, conv)
        .await?
        .iter()
        .filter_map(|r| {
            let content: String = r.get("content");
            match r.get::<String, _>("role").as_str() {
                "user" => Some(Item::User { text: content }),
                "tool" => Some(Item::Tool(Step {
                    id: r.get("id"),
                    label: r.get("label"),
                    ok: !content.starts_with("{\"error\""),
                    href: r.get("href"),
                    changed: r.get::<Option<String>, _>("undo").is_some(),
                    undone: r.get::<i64, _>("undone") != 0,
                })),
                _ if content.trim().is_empty() => None,
                _ => Some(Item::Html {
                    html: html(&content),
                }),
            }
        })
        .collect())
}

/// Claim the undo of a step, so that a double click cannot run it twice.
pub async fn take_undo(pool: &SqlitePool, step: i64) -> anyhow::Result<Undo> {
    let raw: Option<String> = sqlx::query_scalar(
        "UPDATE messages SET undone = 1 WHERE id = ? AND undo IS NOT NULL AND undone = 0 RETURNING undo",
    )
    .bind(step)
    .fetch_optional(pool)
    .await?;
    Ok(serde_json::from_str(
        &raw.ok_or_else(|| missing("change to undo"))?,
    )?)
}

/// The undo failed: offer it again.
pub async fn release_undo(pool: &SqlitePool, step: i64) -> anyhow::Result<()> {
    sqlx::query("UPDATE messages SET undone = 0 WHERE id = ?")
        .bind(step)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_keeps_whole_turns_and_undo_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let p = crate::db::open_chat(&dir.path().join("chat.db"))
            .await
            .unwrap();
        let c = open(&p, None, "First question\nmore").await.unwrap();
        assert_eq!(c.title, "First question");
        let call = ToolCall {
            id: "c1".into(),
            name: "delete_task".into(),
            arguments: json!({"id": 1}),
        };
        for q in ["one", "two"] {
            add(&p, c.id, NewMessage::user(q, Some("Tasks (/tasks)")))
                .await
                .unwrap();
            add(
                &p,
                c.id,
                NewMessage::assistant("", std::slice::from_ref(&call)),
            )
            .await
            .unwrap();
            let o = Outcome {
                result: json!("x".repeat(100)),
                label: "Deleted".into(),
                href: None,
                undo: Some(Undo::RestoreTask { id: 1 }),
                pictures: vec![],
            };
            add_step(&p, c.id, &call, Ok(o)).await.unwrap();
            add(&p, c.id, NewMessage::assistant("Done.", &[]))
                .await
                .unwrap();
        }
        assert_eq!(history(&p, c.id, 10_000).await.unwrap().len(), 8);
        // too small for both turns: the old one goes completely, never half
        let h = history(&p, c.id, 200).await.unwrap();
        assert_eq!(h.len(), 4);
        assert!(h[0].content.starts_with("two\n"));
        assert_eq!(h[1].tool_calls, vec![call]);
        // even a turn that is too big is sent
        assert_eq!(history(&p, c.id, 5).await.unwrap().len(), 4);

        let shown = items(&p, c.id, str::to_string).await.unwrap();
        let Item::Tool(step) = &shown[1] else {
            panic!("{shown:?}")
        };
        assert!(step.changed && step.ok);
        assert!(take_undo(&p, step.id).await.is_ok());
        assert!(take_undo(&p, step.id).await.is_err());
        release_undo(&p, step.id).await.unwrap();
        assert!(take_undo(&p, step.id).await.is_ok());

        delete(&p, c.id).await.unwrap();
        assert!(items(&p, c.id, str::to_string).await.unwrap().is_empty());
    }
}
