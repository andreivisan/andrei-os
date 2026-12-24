//! Interests library: items from Notes + metadata from TMDB / Open Library.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::config::Config;
use crate::sync::notes::NoteDoc;
use crate::text::match_key;
use crate::time::now_iso;

/// Library kind for a folder under Interests, if it is a library folder.
pub fn kind_for_folder(rel_folder: &str) -> Option<&'static str> {
    let mut parts = rel_folder.split('/');
    if match_key(parts.next()?) != "interests" {
        return None;
    }
    match match_key(parts.next()?).as_str() {
        "books" | "reading" => Some("book"),
        "movies" | "films" | "film" | "movie" => Some("film"),
        "tvshows" | "tv" | "shows" | "series" => Some("tv"),
        _ => None,
    }
}

/// Status implied by a list title ("Books I read in 2023", "Movies to watch").
pub fn status_from_list_title(title: &str) -> Option<&'static str> {
    let t = format!(" {} ", title.to_lowercase());
    let want = [
        "to read", "to check", "to watch", "want", "wishlist", "backlog", "queue",
    ];
    let finished = [" read ", " watched ", " seen ", " finished ", " done "];
    if want.iter().any(|w| t.contains(w)) {
        Some("want")
    } else if finished.iter().any(|w| t.contains(w)) {
        Some("finished")
    } else {
        None
    }
}

/// "Score: 8/10", "Rating - 4/5", "My score: 7.5" -> score out of 10.
pub fn parse_score(md: &str) -> Option<f64> {
    let re = Regex::new(
        r"(?im)^\W*(?:my\s+)?(?:score|rating)\s*[:=\-–]\s*(\d+(?:[.,]\d+)?)\s*(?:/\s*(\d+))?",
    )
    .ok()?;
    let c = re.captures(md)?;
    let v: f64 = c.get(1)?.as_str().replace(',', ".").parse().ok()?;
    let scale: f64 = c
        .get(2)
        .and_then(|s| s.as_str().parse().ok())
        .unwrap_or(10.0);
    if scale <= 0.0 {
        return None;
    }
    Some(((v / scale * 10.0) * 10.0).round() / 10.0).filter(|s| (0.0..=10.0).contains(s))
}

/// "Status: reading" in a note.
pub fn parse_status(md: &str) -> Option<&'static str> {
    let re = Regex::new(r"(?im)^\W*status\s*[:=\-–]\s*([a-z ]+)").ok()?;
    let s = re.captures(md)?.get(1)?.as_str().trim().to_lowercase();
    Some(match s.as_str() {
        "want" | "to read" | "to watch" | "wishlist" | "planned" => "want",
        "reading" | "watching" | "in progress" | "started" => "in_progress",
        "read" | "watched" | "finished" | "done" | "seen" => "finished",
        _ => return None,
    })
}

/// Items of a list note: one per line or link card.
pub fn list_items(md: &str) -> Vec<(String, Option<String>)> {
    let link = Regex::new(r"^\[(.+)\]\((\S+)\)$").expect("valid regex");
    let marker = Regex::new(r"^(?:[-*+]\s+(?:\[[ xX]\]\s+)?|\d+[.)]\s+)").expect("valid regex");
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut in_code = false;
    for line in md.lines() {
        let l = line.trim().trim_end_matches('\\').trim();
        if l.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code
            || l.is_empty()
            || l.starts_with('#')
            || l.starts_with('|')
            || l.starts_with('!')
            || l.starts_with('>')
        {
            continue;
        }
        let l = marker.replace(l, "").trim().to_string();
        if l.starts_with("http") || l.starts_with("<http") {
            continue;
        }
        let (title, url) = match link.captures(&l) {
            Some(c) => (
                c[1].replace("\\[", "[").replace("\\]", "]"),
                Some(c[2].to_string()),
            ),
            None => (
                l.replace("**", "").replace('*', "").trim().to_string(),
                None,
            ),
        };
        if title.chars().count() < 2 || !seen.insert(match_key(&title)) {
            continue;
        }
        out.push((title, url));
    }
    out
}

/// "Title: Subtitle" -> ("Title", Some("Title: Subtitle")); plain titles -> (title, None).
pub fn split_title(full: &str) -> (String, Option<String>) {
    match full.split_once(": ") {
        Some((head, _)) if head.chars().count() >= 2 => {
            (head.trim().to_string(), Some(full.trim().to_string()))
        }
        _ => (full.trim().to_string(), None),
    }
}

/// Plural words that make a note in a library folder a list of titles.
fn list_words(kind: &str) -> &'static [&'static str] {
    match kind {
        "film" => &["movies", "films"],
        "tv" => &["shows", "series"],
        _ => &["books"],
    }
}

/// How a note in a library folder is read.
#[derive(Debug, PartialEq)]
pub struct NoteRole {
    pub kind: &'static str,
    /// The note lists titles, one per line, instead of being about one title.
    pub is_list: bool,
    /// The library row ("collection") its title(s) appear in.
    pub collection: Option<String>,
}

/// - A note is a list when its title contains the plural kind word anywhere
///   ("Favourite Christmas Movies", "Books I read in 2023") or starts with
///   the folder's name ("Reading list" in Interests/Reading).
/// - A subfolder names a row: everything in Interests/Movies/Christmas goes
///   to "Christmas Movies", including a list note titled just "Movies".
/// - A list with a descriptive title names its own row, except top-level
///   to-watch/to-read lists, which already make up "My list".
pub fn note_role(rel_folder: &str, title: &str) -> Option<NoteRole> {
    let kind = kind_for_folder(rel_folder)?;
    let parts: Vec<&str> = rel_folder.split('/').collect();
    let kind_folder = parts[1].trim();
    let fkey = match_key(kind_folder);
    let tkey = match_key(title);
    let words = list_words(kind);
    let is_list = title
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| words.contains(&match_key(w).as_str()))
        || (!fkey.is_empty() && tkey.starts_with(&fkey));
    // "Movies" alone says "this is a list", not which one.
    let bare_title = tkey == fkey || words.contains(&tkey.as_str());
    let sub = parts[2..]
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let sub_row = (!sub.is_empty()).then(|| {
        if match_key(&sub).ends_with(&fkey) {
            sub.clone()
        } else {
            format!("{sub} {kind_folder}")
        }
    });
    let collection = if is_list && !bare_title {
        let my_list = sub_row.is_none() && status_from_list_title(title) == Some("want");
        (!my_list).then(|| title.trim().to_string())
    } else {
        sub_row
    };
    Some(NoteRole {
        kind,
        is_list,
        collection,
    })
}

/// One library title, merged from every place it is mentioned.
struct Entry {
    kind: &'static str,
    title: String,
    lookup: Option<String>,
    url: Option<String>,
    status: Option<&'static str>,
    score: Option<f64>,
    note_id: Option<i64>,
}

/// Items and collections from the notes under Interests.
///
/// An item is a title (kind + normalised title), so a film that is in two
/// lists, has its own note and was added in the app is one item in several
/// rows. Its own note wins for title, score and status; lists fill the gaps.
pub async fn sync_from_notes(
    conn: &mut SqliteConnection,
    docs: &[NoteDoc],
    ids: &HashMap<String, i64>,
) -> anyhow::Result<usize> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    // (item key, collection name, list note id, position in the row)
    let mut memberships: Vec<(String, String, Option<i64>, i64)> = Vec::new();
    for d in docs {
        let Some(role) = note_role(&d.rel_folder, &d.title) else {
            continue;
        };
        let note_id = ids.get(&d.apple_id).copied();
        // (display title, lookup title, url)
        let titles: Vec<(String, Option<String>, Option<String>)> = if role.is_list {
            list_items(&d.markdown)
                .into_iter()
                .map(|(full, url)| {
                    let (display, lookup) = split_title(&full);
                    (display, lookup, url)
                })
                .collect()
        } else {
            vec![(d.title.trim().to_string(), None, None)]
        };
        for (pos, (title, lookup, url)) in titles.into_iter().enumerate() {
            let tkey = match_key(&title);
            if tkey.is_empty() {
                continue;
            }
            let key = format!("title:{}:{tkey}", role.kind);
            let e = entries.entry(key.clone()).or_insert_with(|| {
                order.push(key.clone());
                Entry {
                    kind: role.kind,
                    title: title.clone(),
                    lookup: None,
                    url: None,
                    status: None,
                    score: None,
                    note_id: None,
                }
            });
            if role.is_list {
                e.lookup = e.lookup.take().or(lookup);
                e.url = e.url.take().or(url);
                e.status = e.status.or(status_from_list_title(&d.title));
            } else {
                e.title = title;
                e.note_id = note_id;
                e.score = parse_score(&d.markdown);
                e.status = parse_status(&d.markdown).or(e.status);
            }
            if let Some(name) = &role.collection {
                let list_note = if role.is_list { note_id } else { None };
                memberships.push((key, name.clone(), list_note, pos as i64));
            }
        }
    }

    // Existing rows by key, plus rows to adopt by title: older key formats
    // and items added in the app. Adopting keeps scores, summaries, lookup
    // fixes and fetched metadata.
    let rows = sqlx::query("SELECT id, kind, title, source_key FROM library_items ORDER BY id")
        .fetch_all(&mut *conn)
        .await?;
    let mut by_key: HashMap<String, i64> = HashMap::new();
    let mut adoptable: HashMap<String, Vec<i64>> = HashMap::new();
    for r in &rows {
        let id: i64 = r.get("id");
        match r.get::<Option<String>, _>("source_key") {
            Some(k) if k.starts_with("title:") => {
                by_key.insert(k, id);
            }
            _ => {
                let kind: String = r.get("kind");
                let title: String = r.get("title");
                adoptable
                    .entry(format!("title:{kind}:{}", match_key(&title)))
                    .or_default()
                    .push(id);
            }
        }
    }

    let mut item_ids: HashMap<&str, i64> = HashMap::new();
    for key in &order {
        let e = &entries[key];
        let existing = by_key.get(key).copied().or_else(|| {
            adoptable
                .get_mut(key)
                .and_then(|v| (!v.is_empty()).then(|| v.remove(0)))
        });
        let id = match existing {
            Some(id) => {
                // SET expressions see the row's old values, so the CASE
                // compares against the previous title/kind/lookup.
                sqlx::query(
                    "UPDATE library_items SET source_key = ?, note_id = ?, kind = ?,
                        meta_status = CASE WHEN title <> ? OR kind <> ?
                                             OR COALESCE(lookup_title,'') <> COALESCE(?,'')
                                           THEN 'pending' ELSE meta_status END,
                        title = ?, lookup_title = ?, status = COALESCE(?, status),
                        note_score = ?, link_url = ?
                      WHERE id = ?",
                )
                .bind(key)
                .bind(e.note_id)
                .bind(e.kind)
                .bind(&e.title)
                .bind(e.kind)
                .bind(&e.lookup)
                .bind(&e.title)
                .bind(&e.lookup)
                .bind(e.status)
                .bind(e.score)
                .bind(&e.url)
                .bind(id)
                .execute(&mut *conn)
                .await?;
                id
            }
            None => {
                sqlx::query_scalar(
                    "INSERT INTO library_items (source_key, note_id, kind, title, lookup_title, status, note_score, link_url)
                     VALUES (?,?,?,?,?,?,?,?) RETURNING id",
                )
                .bind(key)
                .bind(e.note_id)
                .bind(e.kind)
                .bind(&e.title)
                .bind(&e.lookup)
                .bind(e.status)
                .bind(e.score)
                .bind(&e.url)
                .fetch_one(&mut *conn)
                .await?
            }
        };
        item_ids.insert(key, id);
    }

    // Titles no longer in any note: delete, unless added in the app or given
    // a score/summary there; those stay as app items.
    let rows = sqlx::query(
        "SELECT id, source_key, added_in_app, user_score, summary FROM library_items WHERE source_key IS NOT NULL",
    )
    .fetch_all(&mut *conn)
    .await?;
    for r in rows {
        let key: String = r.get("source_key");
        if entries.contains_key(&key) {
            continue;
        }
        let id: i64 = r.get("id");
        let keep = r.get::<i64, _>("added_in_app") != 0
            || r.get::<Option<f64>, _>("user_score").is_some()
            || r.get::<Option<String>, _>("summary").is_some();
        let sql = if keep {
            "UPDATE library_items SET source_key = NULL, note_id = NULL WHERE id = ?"
        } else {
            "DELETE FROM library_items WHERE id = ?"
        };
        sqlx::query(sql).bind(id).execute(&mut *conn).await?;
    }

    sqlx::query("DELETE FROM library_collections")
        .execute(&mut *conn)
        .await?;
    for (key, name, note_id, pos) in &memberships {
        sqlx::query(
            "INSERT OR IGNORE INTO library_collections (item_id, coll_key, name, note_id, position)
             VALUES (?,?,?,?,?)",
        )
        .bind(item_ids[key.as_str()])
        .bind(match_key(name))
        .bind(name)
        .bind(note_id)
        .bind(pos)
        .execute(&mut *conn)
        .await?;
    }
    Ok(entries.len())
}

// ------------------------------------------------------------------ metadata

#[derive(Debug, Default)]
struct Meta {
    external_id: String,
    year: Option<String>,
    creator: Option<String>,
    genres: Option<String>,
    runtime: Option<String>,
    overview: Option<String>,
    poster_url: Option<String>,
}

fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("AndreiOS/0.1 (personal library)")
        .build()?)
}

fn s(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

/// Among results whose title equals `title`, the most popular one (several
/// works share a title: "The Psychology of Money" 1991 vs 2020); otherwise
/// the search engine's first result.
fn best<'a>(results: &'a [Value], title: &str, field: &str, popularity: &str) -> Option<&'a Value> {
    let key = match_key(title);
    let pop = |r: &Value| r[popularity].as_f64().unwrap_or(0.0);
    results
        .iter()
        .take(10)
        .filter(|r| match_key(r[field].as_str().unwrap_or("")) == key)
        .max_by(|a, b| pop(a).total_cmp(&pop(b)))
        .or(results.first())
}

async fn tmdb(
    client: &reqwest::Client,
    key: &str,
    kind: &str,
    title: &str,
    query: &str,
) -> anyhow::Result<Option<Meta>> {
    let path = if kind == "tv" { "tv" } else { "movie" };
    let auth = |rb: reqwest::RequestBuilder| {
        // v4 read-access tokens are JWTs; v3 keys are 32 hex chars
        if key.starts_with("eyJ") {
            rb.bearer_auth(key)
        } else {
            rb.query(&[("api_key", key)])
        }
    };
    let search: Value = auth(client.get(format!("https://api.themoviedb.org/3/search/{path}")))
        .query(&[("query", query), ("include_adult", "false")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let results = search["results"].as_array().cloned().unwrap_or_default();
    let name_field = if kind == "tv" { "name" } else { "title" };
    let Some(hit) = best(&results, title, name_field, "vote_count") else {
        return Ok(None);
    };
    let id = hit["id"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("tmdb result without id"))?;
    let d: Value = auth(client.get(format!("https://api.themoviedb.org/3/{path}/{id}")))
        .query(&[("append_to_response", "credits")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let genres = d["genres"].as_array().map(|g| {
        g.iter()
            .filter_map(|x| s(&x["name"]))
            .collect::<Vec<_>>()
            .join(", ")
    });
    let (year, runtime, creator) = if kind == "tv" {
        let years = match (
            s(&d["first_air_date"]),
            s(&d["last_air_date"]),
            d["in_production"].as_bool(),
        ) {
            (Some(a), Some(b), Some(false)) if a[..4] != b[..4] => {
                Some(format!("{}–{}", &a[..4], &b[..4]))
            }
            (Some(a), _, Some(true)) => Some(format!("{}–", &a[..4.min(a.len())])),
            (Some(a), _, _) => Some(a[..4.min(a.len())].to_string()),
            _ => None,
        };
        let rt = d["episode_run_time"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_i64)
            .map(|m| format!("{m} min / episode"));
        let seasons = d["number_of_seasons"]
            .as_i64()
            .map(|n| format!("{n} season{}", if n == 1 { "" } else { "s" }));
        let rt = match (rt, seasons) {
            (Some(a), Some(b)) => Some(format!("{b} · {a}")),
            (a, b) => a.or(b),
        };
        let by = d["created_by"].as_array().map(|c| {
            c.iter()
                .filter_map(|x| s(&x["name"]))
                .collect::<Vec<_>>()
                .join(", ")
        });
        (years, rt, by)
    } else {
        let year = s(&d["release_date"]).map(|r| r[..4.min(r.len())].to_string());
        let rt = d["runtime"]
            .as_i64()
            .filter(|m| *m > 0)
            .map(|m| format!("{}h {:02}m", m / 60, m % 60));
        let director = d["credits"]["crew"].as_array().map(|c| {
            c.iter()
                .filter(|x| x["job"] == "Director")
                .filter_map(|x| s(&x["name"]))
                .collect::<Vec<_>>()
                .join(", ")
        });
        (year, rt, director)
    };
    Ok(Some(Meta {
        external_id: format!("tmdb:{path}:{id}"),
        year,
        creator: creator.filter(|c| !c.is_empty()),
        genres: genres.filter(|g| !g.is_empty()),
        runtime,
        overview: s(&d["overview"]),
        poster_url: s(&d["poster_path"]).map(|p| format!("https://image.tmdb.org/t/p/w500{p}")),
    }))
}

async fn ol_search(client: &reqwest::Client, q: &str) -> anyhow::Result<Vec<Value>> {
    let search: Value = client
        .get("https://openlibrary.org/search.json")
        .query(&[
            ("q", q),
            ("limit", "10"),
            (
                "fields",
                "key,title,author_name,first_publish_year,cover_i,subject,readinglog_count",
            ),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(search["docs"].as_array().cloned().unwrap_or_default())
}

async fn open_library(
    client: &reqwest::Client,
    title: &str,
    query: &str,
) -> anyhow::Result<Option<Meta>> {
    let mut docs = ol_search(client, query).await?;
    if docs.is_empty() && query != title {
        docs = ol_search(client, title).await?;
    }
    let Some(hit) = best(&docs, title, "title", "readinglog_count") else {
        return Ok(None);
    };
    let key = s(&hit["key"]).unwrap_or_default();
    let mut overview = None;
    if key.starts_with("/works/") {
        let w: Value = client
            .get(format!("https://openlibrary.org{key}.json"))
            .send()
            .await?
            .json()
            .await
            .unwrap_or_default();
        overview = s(&w["description"]).or_else(|| s(&w["description"]["value"]));
        // strip Open Library's trailing source notes
        overview = overview.map(|o| {
            o.split("\n----------")
                .next()
                .unwrap_or(&o)
                .split("([source]")
                .next()
                .unwrap_or(&o)
                .trim()
                .to_string()
        });
    }
    let subjects = hit["subject"].as_array().map(|a| {
        a.iter()
            .take(3)
            .filter_map(s)
            .collect::<Vec<_>>()
            .join(", ")
    });
    Ok(Some(Meta {
        external_id: format!("openlibrary:{key}"),
        year: hit["first_publish_year"].as_i64().map(|y| y.to_string()),
        creator: hit["author_name"].as_array().map(|a| {
            a.iter()
                .take(3)
                .filter_map(s)
                .collect::<Vec<_>>()
                .join(", ")
        }),
        genres: subjects.filter(|g| !g.is_empty()),
        runtime: None,
        overview,
        poster_url: hit["cover_i"]
            .as_i64()
            .map(|c| format!("https://covers.openlibrary.org/b/id/{c}-L.jpg")),
    }))
}

/// Fetch metadata for items that need it. Returns (updated, warnings).
pub async fn fetch_metadata(
    cfg: &Config,
    pool: &SqlitePool,
    limit: i64,
) -> anyhow::Result<(usize, Vec<String>)> {
    let rows = sqlx::query(
        "SELECT id, kind, title, COALESCE(lookup_override, lookup_title, title) AS query FROM library_items
          WHERE meta_status = 'pending'
             OR (meta_status = 'no_key' AND kind <> 'book' AND ? = 1)
             OR (meta_status = 'error' AND (meta_fetched_at IS NULL OR meta_fetched_at < strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day')))
          ORDER BY id LIMIT ?",
    )
    .bind(cfg.tmdb_api_key.is_some())
    .bind(limit)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok((0, vec![]));
    }
    let client = client()?;
    let mut updated = 0;
    let mut warnings = Vec::new();
    for r in rows {
        let id: i64 = r.get("id");
        let kind: String = r.get("kind");
        let title: String = r.get("title");
        let query: String = r.get("query");
        // With a manual correction, match results against the correction.
        let match_title = split_title(&query).0;
        let res = if kind == "book" {
            open_library(&client, &match_title, &query).await
        } else if let Some(key) = &cfg.tmdb_api_key {
            tmdb(&client, key, &kind, &match_title, &query).await
        } else {
            sqlx::query("UPDATE library_items SET meta_status = 'no_key' WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await?;
            continue;
        };
        match res {
            Ok(Some(m)) => {
                let poster = match &m.poster_url {
                    Some(u) => match download(&client, u).await {
                        Ok(bytes) => {
                            let name = format!("{id}.jpg");
                            std::fs::write(cfg.posters_dir().join(&name), bytes)?;
                            Some(format!("/posters/{name}"))
                        }
                        Err(e) => {
                            warnings.push(format!("poster for {title}: {e}"));
                            None
                        }
                    },
                    None => None,
                };
                sqlx::query(
                    "UPDATE library_items SET external_id=?, year=?, creator=?, genres=?, runtime=?, overview=?,
                            poster_path=COALESCE(?, poster_path), meta_status='ok', meta_fetched_at=? WHERE id=?",
                )
                .bind(&m.external_id)
                .bind(&m.year)
                .bind(&m.creator)
                .bind(&m.genres)
                .bind(&m.runtime)
                .bind(&m.overview)
                .bind(poster)
                .bind(now_iso())
                .bind(id)
                .execute(pool)
                .await?;
                updated += 1;
            }
            Ok(None) => {
                sqlx::query("UPDATE library_items SET meta_status='not_found', meta_fetched_at=? WHERE id=?")
                    .bind(now_iso())
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Err(e) => {
                warnings.push(format!("metadata for {title}: {e}"));
                sqlx::query(
                    "UPDATE library_items SET meta_status='error', meta_fetched_at=? WHERE id=?",
                )
                .bind(now_iso())
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
    }
    Ok((updated, warnings))
}

async fn download(client: &reqwest::Client, url: &str) -> anyhow::Result<Vec<u8>> {
    let resp = client.get(url).send().await?.error_for_status()?;
    let bytes = resp.bytes().await?;
    if bytes.len() < 1024 {
        anyhow::bail!("image too small ({} bytes)", bytes.len());
    }
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_roles() {
        let role = |f: &str, t: &str| note_role(f, t).map(|r| (r.kind, r.is_list, r.collection));
        let row = |s: &str| Some(s.to_string());
        // A subfolder names the row; a list titled just "Movies" is a list.
        assert_eq!(
            role("Interests/Movies/Christmas", "Movies"),
            Some(("film", true, row("Christmas Movies")))
        );
        assert_eq!(
            role("Interests/Movies/Christmas", "Klaus"),
            Some(("film", false, row("Christmas Movies")))
        );
        assert_eq!(
            role("Interests/Movies/Christmas Movies", "Klaus"),
            Some(("film", false, row("Christmas Movies")))
        );
        // A descriptive list title names its own row, wherever it is.
        assert_eq!(
            role("Interests/Movies", "Favourite Christmas Movies"),
            Some(("film", true, row("Favourite Christmas Movies")))
        );
        assert_eq!(
            role("Interests/Books", "Books I read in 2023"),
            Some(("book", true, row("Books I read in 2023")))
        );
        // Top-level to-read/to-watch lists are "My list", not a row of their own.
        assert_eq!(
            role("Interests/Books", "Books to check"),
            Some(("book", true, None))
        );
        assert_eq!(
            role("Interests/TV Shows", "Shows to watch"),
            Some(("tv", true, None))
        );
        // One title per note.
        assert_eq!(
            role("Interests/Movies", "Home Alone"),
            Some(("film", false, None))
        );
        assert_eq!(
            role("Interests/TV Shows", "Severance"),
            Some(("tv", false, None))
        );
        // Not a library folder.
        assert_eq!(role("Interests/CS", "Movies"), None);
        assert_eq!(role("Learning/Rust", "Books"), None);
    }

    #[test]
    fn folders() {
        assert_eq!(kind_for_folder("Interests/Books"), Some("book"));
        assert_eq!(kind_for_folder("Interests/TV Shows"), Some("tv"));
        assert_eq!(kind_for_folder("Interests/Movies"), Some("film"));
        assert_eq!(kind_for_folder("Interests/CS"), None);
        assert_eq!(kind_for_folder("Learning/Books"), None);
    }

    #[test]
    fn list_status() {
        assert_eq!(
            status_from_list_title("Books I read in 2023"),
            Some("finished")
        );
        assert_eq!(status_from_list_title("Books to check"), Some("want"));
        assert_eq!(status_from_list_title("Books to read"), Some("want"));
        assert_eq!(status_from_list_title("Books"), None);
    }

    #[test]
    fn scores() {
        assert_eq!(parse_score("Great.\nScore: 8/10\n"), Some(8.0));
        assert_eq!(parse_score("Rating - 4/5"), Some(8.0));
        assert_eq!(parse_score("my score: 7,5"), Some(7.5));
        assert_eq!(parse_score("No score here"), None);
        assert_eq!(parse_score("Score: 15/10"), None);
    }

    #[test]
    fn split_titles() {
        assert_eq!(
            split_title("Late Bloomers: The Hidden Strengths"),
            (
                "Late Bloomers".into(),
                Some("Late Bloomers: The Hidden Strengths".into())
            )
        );
        assert_eq!(split_title("The Alchemist"), ("The Alchemist".into(), None));
    }

    #[test]
    fn items_from_list() {
        let md = "A man’s search for meaning\\\nThe Alchemist\n\n[System Design Interview](https://amzn.eu/x)\n\nhttps://www.amazon.nl/x\n\n- The Alchemist\n";
        let items = list_items(md);
        assert_eq!(
            items,
            vec![
                ("A man’s search for meaning".into(), None),
                ("The Alchemist".into(), None),
                (
                    "System Design Interview".into(),
                    Some("https://amzn.eu/x".into())
                ),
            ]
        );
    }
}
