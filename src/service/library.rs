use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};

use super::{double_option, invalid, missing};
use crate::text::match_key;

pub const KINDS: &[&str] = &["film", "tv", "book"];
pub const STATUSES: &[&str] = &["want", "in_progress", "finished"];

/// Partial update. Absent fields are untouched; `null` clears.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemPatch {
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub user_score: Option<Option<f64>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub status: Option<Option<String>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub summary: Option<Option<String>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub lookup_override: Option<Option<String>>,
}

/// One item per title: adding one that is already there returns it.
/// The flag says whether the item is new.
pub async fn create(pool: &SqlitePool, kind: &str, title: &str) -> anyhow::Result<(i64, bool)> {
    if !KINDS.contains(&kind) {
        return Err(invalid("kind must be film, tv or book"));
    }
    let title = title.trim();
    if title.is_empty() {
        return Err(invalid("title is required"));
    }
    let key = match_key(title);
    let same_kind: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, title FROM library_items WHERE kind = ?")
            .bind(kind)
            .fetch_all(pool)
            .await?;
    if let Some((id, _)) = same_kind.iter().find(|(_, t)| match_key(t) == key) {
        return Ok((*id, false));
    }
    let id = sqlx::query_scalar(
        "INSERT INTO library_items (kind, title, status, added_in_app) VALUES (?,?, 'want', 1) RETURNING id",
    )
    .bind(kind)
    .bind(title)
    .fetch_one(pool)
    .await?;
    Ok((id, true))
}

/// Returns true when the metadata has to be looked up again.
pub async fn update(pool: &SqlitePool, id: i64, p: ItemPatch) -> anyhow::Result<bool> {
    let trimmed = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("UPDATE library_items SET id = id");
    if let Some(score) = p.user_score {
        if score.is_some_and(|s| !(0.0..=10.0).contains(&s)) {
            return Err(invalid("score must be between 0 and 10"));
        }
        qb.push(", user_score = ")
            .push_bind(score.map(|s| (s * 10.0).round() / 10.0));
    }
    if let Some(status) = p.status.map(trimmed) {
        if status.as_deref().is_some_and(|s| !STATUSES.contains(&s)) {
            return Err(invalid("status must be want, in_progress or finished"));
        }
        qb.push(", status = ").push_bind(status);
    }
    if let Some(summary) = p.summary.map(trimmed) {
        qb.push(", summary = ").push_bind(summary);
    }
    let lookup = p.lookup_override.map(trimmed);
    let refetch = lookup.is_some();
    if let Some(l) = lookup {
        qb.push(", meta_status = 'pending', lookup_override = ")
            .push_bind(l);
    }
    qb.push(" WHERE id = ").push_bind(id);
    if qb.build().execute(pool).await?.rows_affected() == 0 {
        return Err(missing("item"));
    }
    Ok(refetch)
}

pub async fn delete(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let source: Option<Option<String>> =
        sqlx::query_scalar("SELECT source_key FROM library_items WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    match source {
        None => Err(missing("item")),
        Some(Some(_)) => Err(invalid(
            "This title comes from Apple Notes: remove it there.",
        )),
        Some(None) => {
            sqlx::query("DELETE FROM library_items WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await?;
            Ok(())
        }
    }
}

/// The fields a person can edit, as a patch that puts them back.
pub async fn snapshot(pool: &SqlitePool, id: i64) -> anyhow::Result<ItemPatch> {
    let r = sqlx::query("SELECT user_score, status, summary FROM library_items WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| missing("item"))?;
    Ok(ItemPatch {
        user_score: Some(r.get("user_score")),
        status: Some(r.get("status")),
        summary: Some(r.get("summary")),
        lookup_override: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_item_per_title_and_validated_edits() {
        let p = crate::db::open_memory().await.unwrap();
        let (id, new) = create(&p, "film", "Blade Runner").await.unwrap();
        assert!(new);
        assert_eq!(
            create(&p, "film", " blade runner ").await.unwrap(),
            (id, false)
        );
        assert!(create(&p, "game", "Doom").await.is_err());

        let bad = ItemPatch {
            user_score: Some(Some(11.0)),
            ..Default::default()
        };
        assert!(update(&p, id, bad).await.is_err());
        let ok = ItemPatch {
            user_score: Some(Some(9.5)),
            status: Some(Some("finished".into())),
            ..Default::default()
        };
        assert!(!update(&p, id, ok).await.unwrap());
        assert_eq!(snapshot(&p, id).await.unwrap().user_score, Some(Some(9.5)));
        assert!(update(&p, 999, ItemPatch::default()).await.is_err());
        delete(&p, id).await.unwrap();
    }
}
