//! Conversations, in their own database (`Config::chat_db_path`).

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde_json::json;
use sqlx::sqlite::SqliteRow;
use sqlx::{FromRow, Row, SqlitePool};

use super::provider::{Msg, Role, ToolCall};
use super::tools::{Outcome, Undo};
use crate::service::{invalid, missing};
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
    User {
        text: String,
        pictures: Vec<Picture>,
    },
    Html {
        html: String,
    },
    Tool(Step),
}

/// A picture sent with a message. It is kept here as the model gets it, so it
/// goes when the conversation does.
#[derive(Debug, Clone, Serialize, FromRow, PartialEq)]
pub struct Picture {
    pub id: i64,
    pub width: i64,
    pub height: i64,
}

/// A picture takes about as much of the context window as this much text.
pub const PICTURE_CHARS: usize = 3_600;

#[derive(Default)]
pub struct NewMessage<'a> {
    role: &'static str,
    content: &'a str,
    context: Option<&'a str>,
    tool_calls: Option<String>,
    pictures: &'a [i64],
}

impl<'a> NewMessage<'a> {
    pub fn user(content: &'a str, context: Option<&'a str>, pictures: &'a [i64]) -> Self {
        Self {
            role: "user",
            content,
            context,
            pictures,
            ..Default::default()
        }
    }
    pub fn assistant(content: &'a str, calls: &[ToolCall]) -> Self {
        Self {
            role: "assistant",
            content,
            tool_calls: (!calls.is_empty()).then(|| json!(calls).to_string()),
            ..Default::default()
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
    let mut tx = crate::db::write(pool).await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO messages (conversation_id, role, content, context, tool_calls) VALUES (?,?,?,?,?) RETURNING id")
        .bind(conv)
        .bind(m.role)
        .bind(m.content)
        .bind(m.context)
        .bind(m.tool_calls)
        .fetch_one(&mut *tx)
        .await?;
    for picture in m.pictures {
        sqlx::query("UPDATE pictures SET message_id = ? WHERE id = ? AND message_id IS NULL")
            .bind(id)
            .bind(picture)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Keep a picture for the message that is being written.
pub async fn add_picture(
    pool: &SqlitePool,
    jpeg: &[u8],
    (width, height): (u32, u32),
) -> anyhow::Result<Picture> {
    // those that were never sent
    sqlx::query(
        "DELETE FROM pictures WHERE message_id IS NULL
            AND created_at < strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day')",
    )
    .execute(pool)
    .await?;
    Ok(sqlx::query_as(
        "INSERT INTO pictures (width, height, jpeg) VALUES (?,?,?) RETURNING id, width, height",
    )
    .bind(width)
    .bind(height)
    .bind(jpeg)
    .fetch_one(pool)
    .await?)
}

pub async fn picture(pool: &SqlitePool, id: i64) -> anyhow::Result<Vec<u8>> {
    sqlx::query_scalar("SELECT jpeg FROM pictures WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| missing("picture"))
}

/// Before anything is saved: are they all here, and not in a message yet?
pub async fn check_pictures(pool: &SqlitePool, ids: &[i64]) -> anyhow::Result<()> {
    for id in ids {
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pictures WHERE id = ? AND message_id IS NULL)",
        )
        .bind(id)
        .fetch_one(pool)
        .await?;
        if !ready {
            return Err(invalid("a picture is no longer there, please add it again"));
        }
    }
    Ok(())
}

/// The pictures of a conversation, by message.
async fn pictures(pool: &SqlitePool, conv: i64) -> anyhow::Result<HashMap<i64, Vec<Picture>>> {
    let rows = sqlx::query(
        "SELECT p.id, p.width, p.height, p.message_id FROM pictures p
           JOIN messages m ON m.id = p.message_id WHERE m.conversation_id = ? ORDER BY p.id",
    )
    .bind(conv)
    .fetch_all(pool)
    .await?;
    let mut all: HashMap<i64, Vec<Picture>> = HashMap::new();
    for r in &rows {
        let of = all.entry(r.get("message_id")).or_default();
        of.push(Picture::from_row(r)?);
    }
    Ok(all)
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
/// with everything that followed) that fit into `budget` characters. A model
/// that cannot `see` is told that there were pictures.
pub async fn history(
    pool: &SqlitePool,
    conv: i64,
    budget: usize,
    see: bool,
) -> anyhow::Result<Vec<Msg>> {
    let mut pictures = pictures(pool, conv).await?;
    let mut turns: Vec<Vec<Msg>> = vec![];
    let mut shown: Vec<Vec<Picture>> = vec![]; // with the question of each turn
    for r in messages(pool, conv).await? {
        let content: String = r.get("content");
        let undone = r.get::<i64, _>("undone") != 0;
        let msg = match r.get::<String, _>("role").as_str() {
            "user" => {
                turns.push(vec![]);
                let seen = pictures.remove(&r.get("id")).unwrap_or_default();
                let content = if content.is_empty() {
                    "What does this show?".into()
                } else {
                    content
                };
                let unseen = match seen.len() {
                    n if n > 0 && !see => format!("{n} picture(s), which you cannot see. "),
                    _ => String::new(),
                };
                shown.push(if see { seen } else { vec![] });
                let page = r
                    .get::<Option<String>, _>("context")
                    .map(|page| format!("Open page: {page} "))
                    .unwrap_or_default();
                // Said here as well: models copy the language of the question,
                // whatever their instructions say.
                Msg::new(
                    Role::User,
                    format!("{content}\n\n({unseen}{page}Answer in English.)"),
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
        let said: usize = turn.iter().map(|m| m.content.len()).sum();
        let size = said + shown[i].len() * PICTURE_CHARS;
        if size > left {
            break;
        }
        left -= size;
        from = i;
    }
    for (turn, pictures) in turns.iter_mut().zip(&shown).skip(from) {
        for p in pictures {
            turn[0]
                .images
                .push(STANDARD.encode(picture(pool, p.id).await?));
        }
    }
    Ok(turns.drain(from..).flatten().collect())
}

/// The conversation as the person sees it.
pub async fn items(
    pool: &SqlitePool,
    conv: i64,
    html: impl Fn(&str) -> String,
) -> anyhow::Result<Vec<Item>> {
    let mut pictures = pictures(pool, conv).await?;
    Ok(messages(pool, conv)
        .await?
        .iter()
        .filter_map(|r| {
            let content: String = r.get("content");
            match r.get::<String, _>("role").as_str() {
                "user" => Some(Item::User {
                    text: content,
                    pictures: pictures.remove(&r.get("id")).unwrap_or_default(),
                }),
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
            add(&p, c.id, NewMessage::user(q, Some("Tasks (/tasks)"), &[]))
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
        assert_eq!(history(&p, c.id, 10_000, true).await.unwrap().len(), 8);
        // too small for both turns: the old one goes completely, never half
        let h = history(&p, c.id, 200, true).await.unwrap();
        assert_eq!(h.len(), 4);
        assert!(h[0].content.starts_with("two\n"));
        assert_eq!(h[1].tool_calls, vec![call]);
        // even a turn that is too big is sent
        assert_eq!(history(&p, c.id, 5, true).await.unwrap().len(), 4);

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

    #[tokio::test]
    async fn pictures_belong_to_one_message_and_go_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let p = crate::db::open_chat(&path).await.unwrap();
        let c = open(&p, None, "Look").await.unwrap();
        let a = add_picture(&p, b"one", (4, 3)).await.unwrap();
        let b = add_picture(&p, b"two", (3, 4)).await.unwrap();
        check_pictures(&p, &[a.id, b.id]).await.unwrap();
        assert!(check_pictures(&p, &[99]).await.is_err());
        let ids = [a.id, b.id];
        add(&p, c.id, NewMessage::user("Look", None, &ids))
            .await
            .unwrap();
        assert!(check_pictures(&p, &[a.id]).await.is_err(), "sent already");
        add(&p, c.id, NewMessage::assistant("Two.", &[]))
            .await
            .unwrap();
        let late = add_picture(&p, b"three", (1, 1)).await.unwrap();
        add(&p, c.id, NewMessage::user("", None, &[late.id]))
            .await
            .unwrap();

        let h = history(&p, c.id, 100_000, true).await.unwrap();
        assert_eq!(
            h[0].images,
            [STANDARD.encode("one"), STANDARD.encode("two")]
        );
        assert!(h[2].content.starts_with("What does this show?"));
        assert_eq!(h[2].images.len(), 1);
        // the older turn no longer fits because of its pictures
        let h = history(&p, c.id, PICTURE_CHARS * 2, true).await.unwrap();
        assert_eq!((h.len(), h[0].images.len()), (1, 1));
        let h = history(&p, c.id, PICTURE_CHARS * 2, false).await.unwrap();
        assert!(h.iter().all(|m| m.images.is_empty()));
        assert!(h[0].content.contains("2 picture(s), which you cannot see."));

        let shown = items(&p, c.id, str::to_string).await.unwrap();
        let Item::User { pictures, .. } = &shown[0] else {
            panic!("{shown:?}")
        };
        assert_eq!(pictures, &[a.clone(), b]);

        // opening it again changes nothing
        p.close().await;
        let p = crate::db::open_chat(&path).await.unwrap();
        assert_eq!(picture(&p, a.id).await.unwrap(), b"one");
        // never sent: gone the next day
        let left = add_picture(&p, b"x", (1, 1)).await.unwrap();
        sqlx::query("UPDATE pictures SET created_at = '2020-01-01T00:00:00Z'")
            .execute(&p)
            .await
            .unwrap();
        let new = add_picture(&p, b"y", (1, 1)).await.unwrap();
        assert!(picture(&p, left.id).await.is_err());
        assert!(picture(&p, a.id).await.is_ok(), "that one was sent");
        delete(&p, c.id).await.unwrap();
        let rest: Vec<i64> = sqlx::query_scalar("SELECT id FROM pictures")
            .fetch_all(&p)
            .await
            .unwrap();
        assert_eq!(rest, [new.id]);
    }
}
